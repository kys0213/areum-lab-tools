//! Growing pauses between attempts at something that is down.

use std::time::Duration;

use tokio::time::Instant;

/// The last one repeats, and is short enough that messages arrive within a
/// minute of the other side coming back.
const STEPS: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

#[derive(Debug, Default)]
pub(super) struct Pause {
    failures: usize,
    until: Option<Instant>,
}

impl Pause {
    pub(super) fn is_on(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() < until)
    }

    pub(super) fn after_failure(&mut self) {
        self.after_failure_until(None);
    }

    /// Lasts at least as long as the other side asked for.
    pub(super) fn after_failure_until(&mut self, retry_after_ms: Option<u64>) {
        let step = STEPS[self.failures.min(STEPS.len() - 1)];
        self.failures += 1;
        let asked_for = Duration::from_millis(retry_after_ms.unwrap_or(0));
        self.until = Some(Instant::now() + step.max(asked_for));
    }

    pub(super) fn after_success(&mut self) {
        *self = Self::default();
    }
}
