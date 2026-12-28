//! Queueing beside a delivery (#699 queue-beside-typing).
//!
//! A delivery holds its agent's lifecycle lock while it types, which can take minutes. A
//! queue-only send writes one file and never types, yet it needs the lifecycle lock too: a
//! rename, revive, stop or replace must not move the queue under it. Two more lock files let
//! it go ahead when, and only when, the holder is a delivery:
//!
//! * `locks/NAME.typing.lock`: a delivery holds it exclusively, inside its lifecycle hold.
//! * `locks/NAME.intake.lock`: a sender holds it shared while it queues beside that delivery.
//!
//! The sender takes the intake lock first and then looks for the typing lock. Finding it held
//! proves that a delivery has the lifecycle lock. That delivery takes the intake lock
//! exclusively before it lets go of the typing lock, so its lifecycle hold outlasts every sender
//! that saw it, and nothing that moves an agent can start in between.
//!
//! A build that knows neither file neither marks nor looks, and waits as it always did.

use super::*;

/// How long a delivery tries to mark itself, against senders looking at the file for an
/// instant each. Unmarked, it only makes queue-only senders wait as they used to.
const MARK_WAIT: Duration = Duration::from_secs(1);

fn intake_paths(registry: &Path, agent: &str) -> (PathBuf, PathBuf) {
    let locks = agent_queue::registry::locks_directory(registry);
    (
        locks.join(format!("{agent}.typing.lock")),
        locks.join(format!("{agent}.intake.lock")),
    )
}

/// Whether another process, or another open description, holds `file` exclusively.
fn held_exclusively(file: &File) -> bool {
    match FileExt::try_lock_shared(file) {
        Ok(()) => {
            let _ = FileExt::unlock(file);
            false
        }
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    }
}

/// A delivery's mark that it holds the lifecycle lock only to type. Declared after the
/// lifecycle guard, so it is dropped first.
#[must_use]
pub(super) struct TypingMark {
    typing: File,
    intake: File,
}

impl Drop for TypingMark {
    fn drop(&mut self) {
        // Senders that saw the mark finish first. Each one only writes a file.
        let _ = FileExt::lock_exclusive(&self.intake);
        let _ = FileExt::unlock(&self.typing);
        let _ = FileExt::unlock(&self.intake);
    }
}

/// The typing file of one agent, as a waiting sender looks at it.
pub(super) struct TypingProbe {
    typing: File,
}

/// `inner`, also cancelled once a delivery's mark is seen, which `seen` then says.
pub(super) struct UntilTyping<'a> {
    pub(super) inner: &'a dyn agent::AgentRuntime,
    pub(super) probe: &'a TypingProbe,
    pub(super) seen: std::cell::Cell<bool>,
}

impl agent::AgentRuntime for UntilTyping<'_> {
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }
    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }
    fn cancelled(&self) -> bool {
        if self.inner.cancelled() {
            return true;
        }
        if held_exclusively(&self.probe.typing) {
            self.seen.set(true);
        }
        self.seen.get()
    }
}

/// What came of queueing beside a delivery.
pub(super) enum Beside {
    /// The send is answered; nothing more to do.
    Answered(Box<QueueResult>),
    /// The delivery ended meanwhile: wait for the lifecycle lock again.
    Ended,
    /// This send needs the lifecycle lock whoever holds it.
    NeedsLock,
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Mark the lifecycle hold the caller has as a delivery's. `None`, for an agent still in
    /// registry layout 1 or when the files cannot be used, changes nothing but how long
    /// queue-only senders wait.
    pub(super) fn mark_typing(&self, agent: &str) -> Option<TypingMark> {
        let (typing, intake) = self.open_intake(agent)?;
        let until = Instant::now() + MARK_WAIT;
        loop {
            match FileExt::try_lock_exclusive(&typing) {
                Ok(()) => return Some(TypingMark { typing, intake }),
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    fn open_intake(&self, agent: &str) -> Option<(File, File)> {
        let location = agent_queue::registry::locate(&self.registry, agent).ok()?;
        if location != agent_queue::registry::Location::Current {
            return None;
        }
        let (typing, intake) = intake_paths(&self.registry, agent);
        Some((
            agent::open_private_lock(&typing, "agent typing mark").ok()?,
            agent::open_private_lock(&intake, "agent intake lock").ok()?,
        ))
    }

    /// The typing file a queue-only send to `agent_name` watches while it waits.
    pub(super) fn typing_probe(&self, agent_name: &str) -> Option<TypingProbe> {
        let agent = self.resolved_agent_name(agent_name);
        let (typing, _) = self.open_intake(&agent)?;
        Some(TypingProbe { typing })
    }

    /// Queue one prompt while a delivery holds the lifecycle lock, if one still does.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_beside_typing(
        &self,
        agent_name: &str,
        text: &str,
        not_after: Option<u64>,
        supersede_key: Option<&str>,
        message_id: Option<&str>,
        expected_token: Option<&str>,
        kind: SendKind,
    ) -> Result<Beside> {
        let agent = self.resolved_agent_name(agent_name);
        let Some((typing, intake)) = self.open_intake(&agent) else {
            return Ok(Beside::NeedsLock);
        };
        if FileExt::try_lock_shared(&intake).is_err() {
            return Ok(Beside::Ended);
        }
        let _intake = agent_queue::fsio::HeldLock::unregistered(intake);
        if !held_exclusively(&typing) {
            return Ok(Beside::Ended);
        }
        // From here to the end of `_intake` the delivery keeps the lifecycle lock, so the
        // record and the queue stay the ones read here.
        crate::relay::assert_sender_current(self).map_err(fail)?;
        let record = self.load(&agent)?;
        check_send_generation(&record, expected_token)?;
        // Another transport, a finished stamp to clear, and a failed filing to recheck all
        // write what only the lifecycle lock's holder may.
        if record.is_headless() || record.is_cloud() || record.finished().is_some() {
            return Ok(Beside::NeedsLock);
        }
        record.input_allowed()?;
        let queue = self.queue(&record.name)?;
        if let Some(identifier) = message_id {
            if matches!(
                agent::existing_id(&queue, identifier),
                Err(_) | Ok(Some(agent::ExistingId::Failed { .. }))
            ) {
                return Ok(Beside::NeedsLock);
            }
        }
        agent::queue_identified_managed(
            &self.target(&record)?,
            &queue,
            text,
            not_after,
            supersede_key,
            message_id,
            &self.enqueue_stamps(&record),
            kind,
        )
        .map(|result| Beside::Answered(Box::new(result)))
    }
}
