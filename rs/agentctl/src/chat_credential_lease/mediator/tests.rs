use super::*;
use crate::chat_credential_lease::Holder;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Debug, Eq, PartialEq)]
struct Event {
    actor: u64,
    generation: u64,
    operation: Operation,
    receipt: u64,
}

struct FixtureProvider {
    credential: [u8; 32],
    remote: Arc<Mutex<Remote>>,
}

struct Remote {
    expected_digest: sha2::digest::Output<Sha256>,
    next: u64,
    messages: BTreeMap<u64, u64>,
    threads: BTreeMap<u64, u64>,
    events: Vec<Event>,
}

const CHANNEL: u64 = 73;

impl Provider for FixtureProvider {
    fn execute(
        &mut self,
        grant: &Grant,
        actor: &ProcessIdentity,
        operation: Operation,
    ) -> Option<NonZeroU64> {
        let mut remote = self.remote.lock().unwrap();
        if Sha256::digest(self.credential) != remote.expected_digest {
            return None;
        }
        let next = remote.next;
        let receipt = match operation {
            Operation::Inbound(CHANNEL) => 5,
            Operation::Inbound(thread) if remote.threads.contains_key(&thread) => {
                *remote
                    .messages
                    .iter()
                    .rev()
                    .find(|(_, destination)| **destination == thread)?
                    .0
            }
            Operation::Outbound(CHANNEL) => {
                remote.messages.insert(next, CHANNEL);
                next
            }
            Operation::OpenThread(root) if remote.messages.get(&root) == Some(&CHANNEL) => {
                remote.threads.insert(next, root);
                next
            }
            Operation::ReplyThread(thread) if remote.threads.contains_key(&thread) => {
                remote.messages.insert(next, thread);
                next
            }
            _ => return None,
        };
        if receipt == next {
            remote.next += 1;
        }
        remote.events.push(Event {
            actor: actor.pid,
            generation: grant.generation,
            operation,
            receipt,
        });
        NonZeroU64::new(receipt)
    }
}

struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Worker {
    fn start(socket: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "chat_credential_lease::mediator::tests::mediator_fixture_peer",
                "--nocapture",
            ])
            .env_clear()
            .env("FIXTURE_MEDIATOR_SOCKET", socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self {
            input: Some(child.stdin.take().unwrap()),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    fn identity(&self) -> ProcessIdentity {
        observe(u64::from(self.child.id())).unwrap().identity
    }

    fn invoke(
        &mut self,
        mediator: &mut Mediator<FixtureProvider>,
        lease: &Lease,
        generation: u64,
        operation: Operation,
        via_fork: bool,
    ) -> Option<u64> {
        let (code, id) = operation.parts();
        writeln!(
            self.input.as_mut().unwrap(),
            "{generation} {code} {id} {}",
            u8::from(via_fork)
        )
        .unwrap();
        mediator.serve_one(lease).unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(
                self.output.read_line(&mut line).unwrap(),
                0,
                "fixture peer exited"
            );
            if let Some((_, receipt)) = line.split_once("fixture-receipt=") {
                let receipt: u64 = receipt.trim().parse().unwrap();
                return NonZeroU64::new(receipt).map(NonZeroU64::get);
            }
        }
    }

    fn stop(&mut self) {
        drop(self.input.take());
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn mediator_fixture_peer() {
    let Some(socket) = std::env::var_os("FIXTURE_MEDIATOR_SOCKET") else {
        return;
    };
    let socket = PathBuf::from(socket);
    for command in io::stdin().lock().lines() {
        let command = command.unwrap();
        let fields: Vec<u64> = command
            .split_whitespace()
            .map(|value| value.parse().unwrap())
            .collect();
        let [generation, code, id, via_fork]: [u64; 4] = fields.try_into().unwrap();
        let operation = Operation::parse(u8::try_from(code).unwrap(), id).unwrap();
        let receipt = if via_fork == 0 {
            request(&socket, generation, operation).unwrap()
        } else {
            inherited_stream_request(&socket, generation, operation).unwrap()
        };
        println!("fixture-receipt={}", receipt.map_or(0, NonZeroU64::get));
    }
}

fn inherited_stream_request(
    socket: &Path,
    generation: u64,
    operation: Operation,
) -> io::Result<Option<NonZeroU64>> {
    let directory = open_directory(socket.parent().unwrap())?;
    let mut stream = UnixStream::connect(socket_address(&directory))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut ready = [0];
    stream.read_exact(&mut ready)?;
    assert_eq!(ready, [1]);
    let (code, id) = operation.parts();
    let mut frame = [0; REQUEST_LEN];
    frame[..8].copy_from_slice(&generation.to_be_bytes());
    frame[8] = code;
    frame[9..].copy_from_slice(&id.to_be_bytes());
    let fd = stream.as_raw_fd();
    // SAFETY: the child calls only async-signal-safe write and _exit. The
    // descriptor and frame are inherited, as in an alternate forked helper.
    let child = unsafe {
        let child = libc::fork();
        if child == 0 {
            let wrote = libc::write(fd, frame.as_ptr().cast(), frame.len());
            libc::_exit(i32::from(wrote != frame.len() as isize));
        }
        child
    };
    assert!(child > 0);
    let mut status = 0;
    // SAFETY: wait for the specific fixture child and a valid status pointer.
    assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
    assert_eq!(status, 0);
    let mut reply = [0; 8];
    stream.read_exact(&mut reply)?;
    Ok(NonZeroU64::new(u64::from_be_bytes(reply)))
}

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn holder(transport: super::super::Transport, worker: &Worker, helper: &Worker) -> Holder {
    Holder {
        transport,
        process: worker.identity(),
        helpers: vec![helper.identity()],
    }
}

struct LostAck<'a>(&'a mut Mediator<FixtureProvider>);

impl Adapter for LostAck<'_> {
    fn observe(&self, bot: NonZeroU64) -> std::result::Result<Access, AdapterUnavailable> {
        self.0.observe(bot)
    }

    fn grant(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable> {
        self.0.grant(grant)?;
        Err(AdapterUnavailable)
    }

    fn fence(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable> {
        self.0.fence(grant)
    }
}

#[test]
fn credential_mediator_routes_fixture_operations_and_fences_both_directions() {
    use crate::chat_credential_lease::Transport;
    let root = Root(std::env::temp_dir().join(format!("mediator-fixture-{}", std::process::id())));
    DirBuilder::new().mode(0o700).create(&root.0).unwrap();
    let adapter_root = root.0.join("mediator");
    let lease_root = root.0.join("leases");
    DirBuilder::new().mode(0o700).create(&lease_root).unwrap();
    let mut credential = [0; 32];
    File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut credential)
        .unwrap();
    let remote = Arc::new(Mutex::new(Remote {
        expected_digest: Sha256::digest(credential),
        next: 10,
        messages: BTreeMap::new(),
        threads: BTreeMap::new(),
        events: Vec::new(),
    }));
    let provider = || FixtureProvider {
        credential,
        remote: Arc::clone(&remote),
    };
    let bot = NonZeroU64::new(31).unwrap();
    let mut mediator = Mediator::create(&adapter_root, bot, provider()).unwrap();
    let lease = Lease::create(&lease_root, bot, &mediator).unwrap();
    let socket = mediator.socket_path();
    let mut claude = Worker::start(&socket);
    let mut helper = Worker::start(&socket);
    let mut sibling = Worker::start(&socket);
    let claude_holder = holder(Transport::ClaudePlugin, &claude, &helper);
    let initial = lease.grant(0, &claude_holder, &mut mediator).unwrap();
    assert!(Mediator::open(&adapter_root, bot, provider()).is_err());
    let inbound = Operation::Inbound(CHANNEL);
    let outbound = Operation::Outbound(CHANNEL);
    assert_eq!(
        claude.invoke(&mut mediator, &lease, 1, inbound, false),
        Some(5)
    );
    assert_eq!(
        helper.invoke(&mut mediator, &lease, 1, outbound, false),
        Some(10)
    );
    assert_eq!(
        helper.invoke(&mut mediator, &lease, 1, Operation::OpenThread(10), false),
        Some(11)
    );
    assert_eq!(
        claude.invoke(&mut mediator, &lease, 1, Operation::ReplyThread(11), false),
        Some(12)
    );
    assert_eq!(
        sibling.invoke(&mut mediator, &lease, 1, outbound, false),
        None
    );
    assert_eq!(
        claude.invoke(&mut mediator, &lease, 1, outbound, true),
        None
    );
    assert_eq!(
        helper.invoke(&mut mediator, &lease, 0, outbound, false),
        None
    );

    drop(mediator);
    let mut wrong = provider();
    wrong.credential[0] ^= 1;
    let mut wrong = Mediator::open(&adapter_root, bot, wrong).unwrap();
    assert_eq!(helper.invoke(&mut wrong, &lease, 1, outbound, false), None);
    drop(wrong);
    let mut mediator = Mediator::open(&adapter_root, bot, provider()).unwrap();
    let lease = Lease::open(&lease_root, bot).unwrap();
    let thread_read = Operation::Inbound(11);
    assert_eq!(
        helper.invoke(&mut mediator, &lease, 1, thread_read, false),
        Some(12)
    );

    let mut bridge = Worker::start(&socket);
    let mut bridge_helper = Worker::start(&socket);
    let bridge_holder = holder(Transport::Bridge, &bridge, &bridge_helper);
    assert!(lease.release(&initial, &mut mediator).is_err());
    assert_eq!(mediator.observe(bot).unwrap(), Access::Fenced(1));
    assert_eq!(
        bridge.invoke(&mut mediator, &lease, 2, inbound, false),
        None
    );
    claude.stop();
    assert!(lease.release(&initial, &mut mediator).is_err());
    assert_eq!(
        helper.invoke(&mut mediator, &lease, 1, outbound, false),
        None
    );
    assert!(lease.grant(1, &bridge_holder, &mut mediator).is_err());
    helper.stop();
    lease.release(&initial, &mut mediator).unwrap();
    assert_eq!(
        bridge.invoke(&mut mediator, &lease, 2, inbound, false),
        None
    );

    assert!(lease
        .grant(1, &bridge_holder, &mut LostAck(&mut mediator))
        .is_err());
    assert_eq!(lease.status().unwrap().phase, Phase::Granting);
    assert_eq!(
        bridge.invoke(&mut mediator, &lease, 2, outbound, false),
        None
    );
    drop(mediator);
    let mut mediator = Mediator::open(&adapter_root, bot, provider()).unwrap();
    let lease = Lease::open(&lease_root, bot).unwrap();
    let bridge_grant = lease.grant(1, &bridge_holder, &mut mediator).unwrap();
    assert_eq!(
        bridge.invoke(&mut mediator, &lease, 1, inbound, false),
        None
    );
    assert_eq!(
        bridge.invoke(&mut mediator, &lease, 2, thread_read, false),
        Some(12)
    );
    assert_eq!(
        bridge_helper.invoke(&mut mediator, &lease, 2, Operation::ReplyThread(11), false),
        Some(13)
    );
    assert!(lease.release(&bridge_grant, &mut mediator).is_err());
    bridge.stop();
    bridge_helper.stop();
    lease.release(&bridge_grant, &mut mediator).unwrap();

    let mut returned = Worker::start(&socket);
    let mut returned_helper = Worker::start(&socket);
    let returned_holder = holder(Transport::ClaudePlugin, &returned, &returned_helper);
    assert!(lease
        .grant(2, &returned_holder, &mut LostAck(&mut mediator))
        .is_err());
    let failed = lease.status().unwrap().active.unwrap();
    assert_eq!(failed.generation, 3);
    assert_eq!(
        returned.invoke(&mut mediator, &lease, 3, outbound, false),
        None
    );
    assert!(lease.release(&failed, &mut mediator).is_err());
    returned.stop();
    returned_helper.stop();
    lease.release(&failed, &mut mediator).unwrap();

    let mut rollback = Worker::start(&socket);
    let rollback_helper = Worker::start(&socket);
    let rolled_back = lease
        .grant(
            3,
            &holder(Transport::Bridge, &rollback, &rollback_helper),
            &mut mediator,
        )
        .unwrap();
    assert_eq!(rolled_back.generation, 4);
    assert_eq!(
        rollback.invoke(&mut mediator, &lease, 4, thread_read, false),
        Some(13)
    );
    let failed_reverse = lease.status().unwrap().last_release.unwrap();
    assert_eq!(failed_reverse, failed);
    assert!(lease.release(&rolled_back, &mut mediator).is_err());
    rollback.stop();
    drop(rollback_helper);
    lease.release(&rolled_back, &mut mediator).unwrap();

    let mut reverse = Worker::start(&socket);
    let reverse_helper = Worker::start(&socket);
    let reverse_grant = lease
        .grant(
            4,
            &holder(Transport::ClaudePlugin, &reverse, &reverse_helper),
            &mut mediator,
        )
        .unwrap();
    assert_eq!(reverse_grant.generation, 5);
    assert_eq!(
        reverse.invoke(&mut mediator, &lease, 5, Operation::ReplyThread(11), false),
        Some(14)
    );

    let record = |actor: &ProcessIdentity, generation, operation, receipt| Event {
        actor: actor.pid,
        generation,
        operation,
        receipt,
    };
    let remote = remote.lock().unwrap();
    assert_eq!(
        remote.events,
        [
            record(&initial.holder.process, 1, inbound, 5),
            record(&initial.holder.helpers[0], 1, outbound, 10),
            record(&initial.holder.helpers[0], 1, Operation::OpenThread(10), 11),
            record(&initial.holder.process, 1, Operation::ReplyThread(11), 12),
            record(&initial.holder.helpers[0], 1, thread_read, 12),
            record(&bridge_grant.holder.process, 2, thread_read, 12),
            record(
                &bridge_grant.holder.helpers[0],
                2,
                Operation::ReplyThread(11),
                13
            ),
            record(&rolled_back.holder.process, 4, thread_read, 13),
            record(
                &reverse_grant.holder.process,
                5,
                Operation::ReplyThread(11),
                14
            ),
        ]
    );
    assert_eq!(remote.threads, BTreeMap::from([(11, 10)]));
    assert_eq!(
        remote.messages,
        BTreeMap::from([(10, CHANNEL), (12, 11), (13, 11), (14, 11)])
    );
}
