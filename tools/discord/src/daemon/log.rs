//! One line of the daemon's log, with the time it happened. Name messages by
//! id only: what people wrote must not end up in the log file. A line that
//! cannot be written is dropped: a full disk must not stop the daemon.

use std::fmt::Write;

use crate::common::stderr::try_print_line;
use crate::common::time::now_rfc3339;

macro_rules! log {
    ($($arg:tt)*) => {{
        let _ = $crate::daemon::log::write_line(format_args!($($arg)*));
    }};
}

pub(super) use log;

/// What an entry quotes from elsewhere may break the line, so control
/// characters are escaped.
pub(super) fn write_line(entry: std::fmt::Arguments<'_>) -> std::io::Result<()> {
    try_print_line(format_args!(
        "{} daemon: {}",
        now_rfc3339(),
        on_one_line(&entry.to_string())
    ))
}

fn on_one_line(text: &str) -> String {
    text.chars().fold(String::new(), |mut line, c| {
        let _ = match c {
            '\u{2028}' | '\u{2029}' => write!(line, "{}", c.escape_unicode()),
            c if c.is_control() => write!(line, "{}", c.escape_default()),
            c => write!(line, "{c}"),
        };
        line
    })
}

#[cfg(test)]
mod tests {
    use crate::common::stderr::printed;

    #[test]
    fn entry_stays_on_one_line() {
        let quoted = "<html>\r\n\tno \u{1b}[31m 안 \u{2028}x";
        let lines = printed(|| log!("failed: {quoted}"));
        assert_eq!(lines.len(), 1);
        let entry = lines[0].split_once(" daemon: ").unwrap().1;
        assert_eq!(entry, r"failed: <html>\r\n\tno \u{1b}[31m 안 \u{2028}x");
    }
}
