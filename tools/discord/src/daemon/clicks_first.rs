//! Answers button presses while something slow is going on. Discord takes the
//! answer to a press for 3 seconds only, and one Orca send alone may last
//! longer.

use std::collections::VecDeque;
use std::pin::pin;

/// Runs `work` to its end and gives every event that comes in meanwhile to
/// `serve`. What `serve` gives back has to wait: it goes to `held`, in the order
/// it came in.
///
/// `next` must lose nothing when it is dropped halfway; `None` is its end.
pub(super) async fn while_serving<E, T>(
    work: impl Future<Output = T>,
    held: &mut VecDeque<E>,
    mut next: impl AsyncFnMut() -> Option<E>,
    mut serve: impl AsyncFnMut(E) -> Option<E>,
) -> T {
    let mut work = pin!(work);
    let mut has_ended = false;
    loop {
        tokio::select! {
            done = &mut work => return done,
            event = next(), if !has_ended => match event {
                Some(event) => held.extend(serve(event).await),
                None => has_ended = true,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Duration;

    use tokio::time::{Instant, sleep};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn clicks_are_served_during_the_work_and_the_rest_waits_in_order() {
        let start = Instant::now();
        let mut coming: VecDeque<_> = ["message 1", "click 1", "message 2", "click 2"].into();
        let served = RefCell::new(Vec::new());
        let mut held = VecDeque::from(["message 0"]);

        let done = while_serving(
            async {
                sleep(Duration::from_secs(10)).await;
                "done"
            },
            &mut held,
            async || {
                sleep(Duration::from_secs(1)).await;
                coming.pop_front()
            },
            async |event: &'static str| {
                if !event.starts_with("click") {
                    return Some(event);
                }
                served.borrow_mut().push((event, start.elapsed().as_secs()));
                None
            },
        )
        .await;

        assert_eq!(done, "done");
        assert_eq!(start.elapsed().as_secs(), 10);
        assert_eq!(*served.borrow(), [("click 1", 2), ("click 2", 4)]);
        assert_eq!(held, ["message 0", "message 1", "message 2"]);
    }
}
