//! Injected clocks. No test sleeps or reads the wall clock; the coordinator and the node each
//! hold their own, and either can be stepped.

use super::types::Secs;
use std::cell::Cell;
use std::rc::Rc;

/// A source of time in one clock domain.
pub(crate) trait Clock {
    /// The current instant.
    fn now(&self) -> Secs;
}

/// A clock that moves only when told to. Clones share one reading, so a fake node and the test
/// that drives it see the same time.
#[derive(Clone, Debug, Default)]
pub(crate) struct ManualClock(Rc<Cell<Secs>>);

impl ManualClock {
    /// A clock reading `start`.
    pub(crate) fn at(start: Secs) -> Self {
        Self(Rc::new(Cell::new(start)))
    }

    /// Move forward by `secs`.
    pub(crate) fn advance(&self, secs: Secs) {
        self.0.set(self.0.get() + secs);
    }

    /// Jump to `instant`, forward or back (a clock step).
    pub(crate) fn set(&self, instant: Secs) {
        self.0.set(instant);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Secs {
        self.0.get()
    }
}
