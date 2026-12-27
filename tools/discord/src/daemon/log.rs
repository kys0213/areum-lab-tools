//! One line of the daemon's log, with the time it happened. Name messages by
//! id only: what people wrote must not end up in the log file.

macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!(
            "{} daemon: {}",
            $crate::common::time::now_rfc3339(),
            format_args!($($arg)*)
        )
    };
}

pub(super) use log;
