//! `#3410 voice-relay-held-port`: a loopback port that truly refuses connections, for as long as
//! the test holds it.
//!
//! The old way bound `127.0.0.1:0`, noted the port and dropped the listener. That hands the port
//! straight back to the kernel, and tests in one binary run beside each other, so another test's
//! server or fake bridge can be given the same port before this one dials it. The voice relay's
//! bridge-down case opened a socket that way in a gate: it relayed to somebody else's bridge and
//! never reached the 502 it meant to prove.

use std::net::SocketAddr;

use socket2::{Domain, Socket, Type};

/// A loopback port nothing serves. Keep the value alive for the whole claim: dropping it hands
/// the port back, which is the race this exists to close.
#[must_use = "dropping the reservation hands the port back to the kernel"]
pub struct HeldClosedPort {
    // Held for its reservation alone. It never listens, so the kernel refuses every connection
    // to it, and it doesn't set `SO_REUSEADDR`, so nobody else can bind the address meanwhile.
    // That second half carries the guarantee — with reuse set on both sockets, a listener can
    // bind a bound-but-not-listening address, and the standard library sets reuse on every
    // listener it makes.
    _socket: Socket,
    address: SocketAddr,
}

impl HeldClosedPort {
    /// Reserve a port the kernel picks, without listening on it.
    pub fn new() -> Self {
        let socket =
            Socket::new(Domain::IPV4, Type::STREAM, None).expect("a socket to hold a port with");
        let wanted: SocketAddr = "127.0.0.1:0".parse().expect("loopback");
        socket.bind(&wanted.into()).expect("binds a free port");
        let address = socket
            .local_addr()
            .expect("the held address")
            .as_socket()
            .expect("an internet address");
        Self {
            _socket: socket,
            address,
        }
    }

    /// The held address, `127.0.0.1` and the port the kernel picked.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Just the port, for callers that spell the host themselves.
    pub fn port(&self) -> u16 {
        self.address.port()
    }
}

impl Default for HeldClosedPort {
    fn default() -> Self {
        Self::new()
    }
}

#[test]
fn a_held_port_refuses_connections_and_nobody_else_can_bind_it() {
    let held = HeldClosedPort::new();
    // The claim the relay and the other dead-upstream cases rest on: the connection itself is
    // refused, rather than accepted and dropped or left to time out.
    let refused =
        std::net::TcpStream::connect(held.address()).expect_err("nothing serves a held port");
    assert_eq!(
        refused.kind(),
        std::io::ErrorKind::ConnectionRefused,
        "{refused}"
    );
    // And the reason it stays true beside other tests. The standard library sets SO_REUSEADDR
    // here, so this fails the moment the held socket sets it too.
    std::net::TcpListener::bind(held.address())
        .expect_err("a held port can't be taken by another listener");
    // Two reservations are two ports. The old documents proxy case dropped its first port before
    // asking for the second, so the kernel could hand it the same one twice.
    let second = HeldClosedPort::new();
    assert_ne!(held.port(), second.port());
}
