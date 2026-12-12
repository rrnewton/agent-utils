#![cfg(target_os = "linux")]

use super::*;
use agent_queue::identity::observe;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};

fn bot() -> NonZeroU64 {
    NonZeroU64::new(23).unwrap()
}

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "credential-lease-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Sleeper(Child);

impl Sleeper {
    fn start() -> (Self, ProcessIdentity) {
        let child = Command::new("/bin/sleep")
            .arg("120")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start disposable holder fixture");
        let process = Self(child);
        let identity = observe(u64::from(process.0.id())).unwrap().identity;
        (process, identity)
    }

    fn stop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
            self.0.wait().unwrap();
        }
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct FakeHolder {
    owner: Holder,
    transport: Sleeper,
    helper: Sleeper,
}

impl FakeHolder {
    fn start(transport: Transport) -> Self {
        let (main, process) = Sleeper::start();
        let (helper, helper_process) = Sleeper::start();
        Self {
            owner: Holder {
                transport,
                process,
                helpers: vec![helper_process],
            },
            transport: main,
            helper,
        }
    }

    fn stop(&mut self) {
        self.transport.stop();
        self.helper.stop();
    }
}

#[derive(Default, Eq, PartialEq)]
enum Fault {
    #[default]
    None,
    BeforeGrant,
    AfterGrant,
    AfterFence,
}

struct Backend {
    access: Access,
    fault: Fault,
    hold_socket_open: bool,
    grants: u32,
    fences: u32,
}

#[derive(Clone)]
struct FakeAdapter(Arc<Mutex<Backend>>);

impl FakeAdapter {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Backend {
            access: Access::Fenced(0),
            fault: Fault::None,
            hold_socket_open: false,
            grants: 0,
            fences: 0,
        })))
    }

    /// A fake ingress/outbound operation uses the same mediator for both transports.
    fn can_use(&self, grant: &Grant, actor: &ProcessIdentity) -> bool {
        self.observe(grant.bot)
            .is_ok_and(|access| access == Access::Exclusive(Box::new(grant.clone())))
            && grant.holder.processes().any(|process| process == actor)
            && liveness(actor) == ProcessLiveness::Alive
    }

    fn fault(&self, fault: Fault) {
        self.0.lock().unwrap().fault = fault;
    }
}

impl Adapter for FakeAdapter {
    fn observe(&self, identity: NonZeroU64) -> std::result::Result<Access, AdapterUnavailable> {
        assert_eq!(identity, bot());
        Ok(self.0.lock().unwrap().access.clone())
    }

    fn grant(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable> {
        let panic = {
            let mut backend = self.0.lock().unwrap();
            assert_eq!(backend.access, Access::Fenced(grant.generation - 1));
            let fault = std::mem::take(&mut backend.fault);
            if fault == Fault::BeforeGrant {
                return Err(AdapterUnavailable);
            }
            backend.grants += 1;
            backend.access = Access::Exclusive(Box::new(grant.clone()));
            fault == Fault::AfterGrant
        };
        assert!(!panic, "fixture lost the supervisor after grant");
        Ok(())
    }

    fn fence(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable> {
        let panic = {
            let mut backend = self.0.lock().unwrap();
            match &backend.access {
                Access::Exclusive(active) | Access::Closing(active) => assert_eq!(**active, *grant),
                Access::Fenced(previous) => assert_eq!(*previous + 1, grant.generation),
                other => panic!("unexpected fixture access: {other:?}"),
            }
            backend.fences += 1;
            backend.access = if backend.hold_socket_open {
                Access::Closing(Box::new(grant.clone()))
            } else {
                Access::Fenced(grant.generation)
            };
            std::mem::take(&mut backend.fault) == Fault::AfterFence
        };
        assert!(!panic, "fixture lost the supervisor after fence");
        Ok(())
    }
}

#[test]
fn credential_lease_hands_off_in_both_directions_with_a_neither_holder_interval() {
    for (outgoing, incoming) in [
        (Transport::ClaudePlugin, Transport::Bridge),
        (Transport::Bridge, Transport::ClaudePlugin),
    ] {
        let root = Root::new();
        let mut adapter = FakeAdapter::new();
        let lease = Lease::create(&root.0, bot(), &adapter).unwrap();
        let mut old = FakeHolder::start(outgoing);
        let new = FakeHolder::start(incoming);

        let initial = lease.grant(0, &old.owner, &mut adapter).unwrap();
        assert_eq!(initial.generation, 1);
        assert!(adapter.can_use(&initial, &old.owner.helpers[0]));
        assert!(!adapter.can_use(&initial, &new.owner.process));
        assert!(lease.grant(1, &new.owner, &mut adapter).is_err());

        adapter.0.lock().unwrap().hold_socket_open = true;
        assert!(lease.release(&initial, &mut adapter).is_err());
        assert!(!adapter.can_use(&initial, &old.owner.process));
        assert_eq!(
            lease.status().unwrap().phase,
            Phase::Releasing {
                activation_unconfirmed: false
            }
        );
        assert!(lease.grant(1, &new.owner, &mut adapter).is_err());
        old.transport.stop();
        old.helper.stop();
        assert!(
            lease.release(&initial, &mut adapter).is_err(),
            "a live socket keeps the fence unproved"
        );
        adapter.0.lock().unwrap().hold_socket_open = false;
        lease.release(&initial, &mut adapter).unwrap();
        let fenced = lease.status().unwrap();
        assert_eq!(fenced.phase, Phase::Fenced);
        assert_eq!(fenced.last_release.as_ref(), Some(&initial));
        assert_eq!(adapter.observe(bot()).unwrap(), Access::Fenced(1));
        assert!(!adapter.can_use(&initial, &old.owner.process));
        assert!(!adapter.can_use(&initial, &new.owner.process));

        let next = lease.grant(1, &new.owner, &mut adapter).unwrap();
        assert_eq!(next.generation, 2);
        assert!(adapter.can_use(&next, &new.owner.process));
        assert!(!adapter.can_use(&initial, &old.owner.process));
        assert!(lease.release(&initial, &mut adapter).is_err());
        assert_eq!(lease.status().unwrap().last_release, Some(initial));
    }
}

#[test]
fn credential_lease_waits_for_each_exact_process_even_after_mediation_fences() {
    let root = Root::new();
    let mut adapter = FakeAdapter::new();
    let lease = Lease::create(&root.0, bot(), &adapter).unwrap();
    let mut old = FakeHolder::start(Transport::Bridge);
    let new = FakeHolder::start(Transport::ClaudePlugin);
    let grant = lease.grant(0, &old.owner, &mut adapter).unwrap();
    let reason = LeaseError("the prior holder or a helper is not proved exited");

    assert_eq!(lease.release(&grant, &mut adapter), Err(reason));
    assert_eq!(adapter.observe(bot()).unwrap(), Access::Fenced(1));
    old.transport.stop();
    assert_eq!(
        lease.release(&grant, &mut adapter),
        Err(LeaseError(
            "the prior holder or a helper is not proved exited"
        ))
    );
    assert!(lease.grant(1, &new.owner, &mut adapter).is_err());
    old.helper.stop();

    adapter.0.lock().unwrap().access = Access::Uncertain;
    assert!(
        lease.release(&grant, &mut adapter).is_err(),
        "dead processes alone prove no release"
    );
    adapter.0.lock().unwrap().access = Access::Fenced(1);
    lease.release(&grant, &mut adapter).unwrap();
    lease.release(&grant, &mut adapter).unwrap();
    assert_eq!(adapter.0.lock().unwrap().fences, 1);
    assert_eq!(
        lease.grant(1, &new.owner, &mut adapter).unwrap().generation,
        2
    );
}

#[test]
fn credential_lease_resumes_after_side_effects_without_double_granting_or_fencing() {
    let root = Root::new();
    let mut adapter = FakeAdapter::new();
    let lease = Lease::create(&root.0, bot(), &adapter).unwrap();
    let mut old = FakeHolder::start(Transport::ClaudePlugin);
    let other = FakeHolder::start(Transport::Bridge);
    // The fake operation updates its authoritative state before simulating
    // process loss. Unwinding drops the file lock just as supervisor exit does.
    adapter.0.lock().unwrap().fault = Fault::AfterGrant;
    assert!(catch_unwind(AssertUnwindSafe(|| lease.grant(
        0,
        &old.owner,
        &mut adapter
    )))
    .is_err());
    drop(lease);
    let reopened = Lease::open(&root.0, bot()).unwrap();
    assert_eq!(reopened.status().unwrap().phase, Phase::Granting);
    assert!(reopened.grant(0, &other.owner, &mut adapter).is_err());
    let grant = reopened.grant(0, &old.owner, &mut adapter).unwrap();
    assert_eq!(reopened.grant(0, &old.owner, &mut adapter).unwrap(), grant);
    assert_eq!(adapter.0.lock().unwrap().grants, 1);

    adapter.fault(Fault::AfterFence);
    assert!(catch_unwind(AssertUnwindSafe(|| reopened.release(&grant, &mut adapter))).is_err());
    drop(reopened);
    old.stop();
    let reopened = Lease::open(&root.0, bot()).unwrap();
    assert!(matches!(
        reopened.status().unwrap().phase,
        Phase::Releasing { .. }
    ));
    assert!(reopened.grant(1, &other.owner, &mut adapter).is_err());
    reopened.release(&grant, &mut adapter).unwrap();
    assert_eq!(adapter.0.lock().unwrap().fences, 1);
    assert_eq!(
        reopened
            .grant(1, &other.owner, &mut adapter)
            .unwrap()
            .generation,
        2
    );
}

#[test]
fn credential_lease_rolls_back_a_failed_start_under_a_fresh_generation() {
    for (previous, attempted) in [
        (Transport::ClaudePlugin, Transport::Bridge),
        (Transport::Bridge, Transport::ClaudePlugin),
    ] {
        let root = Root::new();
        let mut adapter = FakeAdapter::new();
        let lease = Lease::create(&root.0, bot(), &adapter).unwrap();
        let mut old = FakeHolder::start(previous);
        let original = lease.grant(0, &old.owner, &mut adapter).unwrap();
        assert!(lease.release(&original, &mut adapter).is_err());
        old.stop();
        lease.release(&original, &mut adapter).unwrap();

        let mut successor = FakeHolder::start(attempted);
        adapter.fault(Fault::BeforeGrant);
        assert!(lease.grant(1, &successor.owner, &mut adapter).is_err());
        let reopened = Lease::open(&root.0, bot()).unwrap();
        let attempt = reopened.status().unwrap().active.unwrap();
        assert_eq!(attempt.generation, 2);
        assert_eq!(adapter.observe(bot()).unwrap(), Access::Fenced(1));
        assert!(!adapter.can_use(&attempt, &successor.owner.process));
        successor.stop();
        reopened.release(&attempt, &mut adapter).unwrap();
        assert_eq!(adapter.observe(bot()).unwrap(), Access::Fenced(2));
        let rollback = FakeHolder::start(previous);
        let back = reopened.grant(2, &rollback.owner, &mut adapter).unwrap();
        assert_eq!(back.generation, 3);
        assert_ne!(back.holder.process, original.holder.process);
        assert!(adapter.can_use(&back, &rollback.owner.process));
        assert!(!adapter.can_use(&original, &old.owner.process));
        assert!(reopened.release(&attempt, &mut adapter).is_err());
    }
}

#[test]
fn credential_lease_serializes_two_contenders_and_refuses_to_reset_missing_state() {
    let root = Root::new();
    let adapter = FakeAdapter::new();
    let first = Lease::create(&root.0, bot(), &adapter).unwrap();
    let second = Lease::open(&root.0, bot()).unwrap();
    let claude = FakeHolder::start(Transport::ClaudePlugin);
    let bridge = FakeHolder::start(Transport::Bridge);
    let barrier = Barrier::new(2);
    std::thread::scope(|threads| {
        let a = threads.spawn(|| {
            barrier.wait();
            first.grant(0, &claude.owner, &mut adapter.clone())
        });
        let b = threads.spawn(|| {
            barrier.wait();
            second.grant(0, &bridge.owner, &mut adapter.clone())
        });
        let winners = [a.join().unwrap(), b.join().unwrap()]
            .into_iter()
            .flatten()
            .count();
        assert_eq!(winners, 1);
    });
    assert_eq!(adapter.0.lock().unwrap().grants, 1);
    let journal = root.0.join(bot().to_string()).join("state.json");
    let recorded = fs::read_to_string(&journal).unwrap();
    assert!(!recorded.contains("credential"));
    assert!(!recorded.contains("token"));
    fs::remove_file(journal).unwrap();
    assert!(Lease::open(&root.0, bot()).is_err());
    assert!(Lease::create(&root.0, bot(), &adapter).is_err());
}
