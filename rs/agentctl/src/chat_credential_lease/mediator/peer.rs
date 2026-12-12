//! Peer proof for one fixed-size Unix stream request. Connection credentials
//! alone survive descriptor passing. Require matching kernel message credentials.

use super::*;
use std::mem::{size_of, zeroed};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

pub(super) fn readable(fd: RawFd, timeout: Duration) -> bool {
    let mut event = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one initialized poll descriptor, bounded timeout.
    let ready = unsafe {
        libc::poll(
            &mut event,
            1,
            i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX),
        )
    };
    ready == 1 && event.revents & libc::POLLIN != 0
}

fn state_of(pidfd: &OwnedFd) -> bool {
    let mut event = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one initialized poll descriptor; no wait.
    let result = unsafe { libc::poll(&mut event, 1, 0) };
    result == 0 && event.revents == 0
}

fn peer_pin(stream: &UnixStream) -> Option<OwnedFd> {
    let mut descriptor: RawFd = -1;
    let mut length = size_of::<RawFd>() as libc::socklen_t;
    // SAFETY: getsockopt writes a descriptor to the sized output pointer.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERPIDFD,
            std::ptr::addr_of_mut!(descriptor).cast(),
            &mut length,
        )
    };
    if result != 0 || descriptor < 0 {
        return None;
    }
    // SAFETY: successful SO_PEERPIDFD returned a new owned descriptor.
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    (length as usize == size_of::<RawFd>()).then_some(descriptor)
}

pub(super) fn request(stream: &mut UnixStream) -> Option<(ProcessIdentity, [u8; REQUEST_LEN])> {
    let (pid, uid) = crate::headless::approval::peer_credentials(stream)?;
    let pin = peer_pin(stream)?;
    // SAFETY: getuid takes no arguments.
    if uid != unsafe { libc::getuid() } || !state_of(&pin) {
        return None;
    }
    let actor = observe(u64::from(pid)).ok()?.identity;
    if !state_of(&pin) {
        return None;
    }
    let enable: libc::c_int = 1;
    // SAFETY: setsockopt reads the initialized integer of the given size.
    if unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PASSCRED,
            std::ptr::addr_of!(enable).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    } != 0
    {
        return None;
    }

    // Send readiness only after SO_PASSCRED is installed. A conforming peer
    // writes the complete frame in one call.
    stream.write_all(&[1]).ok()?;
    let mut frame = [0u8; REQUEST_LEN + 1];
    let mut iov = libc::iovec {
        iov_base: frame.as_mut_ptr().cast(),
        iov_len: frame.len(),
    };
    // usize alignment satisfies cmsghdr alignment. Room for credentials and
    // unexpected ancillary data, including descriptor passing.
    let mut control = [0usize; 16];
    // SAFETY: zero is a valid starting value for msghdr's pointers and integers.
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    // SAFETY: buffers and message remain live for recvmsg; received descriptors
    // are marked close-on-exec and closed below even when we refuse the frame.
    let received =
        unsafe { libc::recvmsg(stream.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if received < 0 {
        return None;
    }

    let mut sender = None;
    let mut valid = message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0;
    // SAFETY: libc walks ancillary records filled by the kernel into control.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while let Some(value) = header.as_ref() {
            let data = libc::CMSG_DATA(header);
            let payload = value.cmsg_len.saturating_sub(libc::CMSG_LEN(0) as usize);
            match (value.cmsg_level, value.cmsg_type) {
                (libc::SOL_SOCKET, libc::SCM_CREDENTIALS)
                    if payload == size_of::<libc::ucred>() && sender.is_none() =>
                {
                    sender = Some(data.cast::<libc::ucred>().read_unaligned());
                }
                (libc::SOL_SOCKET, libc::SCM_RIGHTS) => {
                    for offset in 0..(payload / size_of::<RawFd>()) {
                        let descriptor = data.cast::<RawFd>().add(offset).read_unaligned();
                        if descriptor >= 0 {
                            drop(OwnedFd::from_raw_fd(descriptor));
                        }
                    }
                    valid = false;
                }
                _ => valid = false,
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    let sender = sender?;
    if !valid
        || received as usize != REQUEST_LEN
        || sender.pid != pid as libc::pid_t
        || sender.uid != uid
        || !state_of(&pin)
        || liveness(&actor) != ProcessLiveness::Alive
    {
        return None;
    }
    Some((actor, frame[..REQUEST_LEN].try_into().ok()?))
}
