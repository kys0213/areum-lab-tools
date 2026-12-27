//! One line of the daemon's log, with the time it happened. Name messages by
//! id only: what people wrote must not end up in the log file. A line that
//! cannot be written is dropped: a full disk must not stop the daemon.

macro_rules! log {
    ($($arg:tt)*) => {
        $crate::common::stderr::print_line(format_args!(
            "{} daemon: {}",
            $crate::common::time::now_rfc3339(),
            format_args!($($arg)*)
        ))
    };
}

pub(super) use log;
