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
        let step = self.failures.min(STEPS.len() - 1);
        self.failures += 1;
        self.until = Some(Instant::now() + STEPS[step]);
    }

    pub(super) fn after_success(&mut self) {
        *self = Self::default();
    }
}
