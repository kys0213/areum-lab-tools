//! Diagnostics that must not end the process. `eprintln!` panics when stderr
//! cannot be written, and a background daemon's stderr is a file.

use std::io::Write;

pub(crate) fn print_line(line: std::fmt::Arguments<'_>) {
    let _ = try_print_line(line);
}

pub(crate) fn try_print_line(line: std::fmt::Arguments<'_>) -> std::io::Result<()> {
    #[cfg(test)]
    {
        if IS_FULL.get() {
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        PRINTED.with_borrow_mut(|lines| lines.push(line.to_string()));
    }
    std::io::stderr().write_all(format!("{line}\n").as_bytes())
}

#[cfg(test)]
thread_local! {
    static PRINTED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static IS_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether nothing can be printed on this thread.
#[cfg(test)]
pub(crate) fn set_full(is_full: bool) {
    IS_FULL.set(is_full);
}

/// The lines printed on this thread since the last call.
#[cfg(test)]
pub(crate) fn take_printed() -> Vec<String> {
    PRINTED.take()
}

/// The lines `work` prints on this thread.
#[cfg(test)]
pub(crate) fn printed(work: impl FnOnce()) -> Vec<String> {
    take_printed();
    work();
    take_printed()
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    const CHILD_ENV: &str = "DISCORD_TEST_PRINTS_TO_CLOSED_STDERR";

    /// The parent runs this very test again with a stderr nobody reads.
    #[test]
    fn a_line_that_cannot_be_written_is_dropped() {
        if std::env::var_os(CHILD_ENV).is_some() {
            print_line(format_args!("lost"));
            return;
        }
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("common::stderr::tests::a_line_that_cannot_be_written_is_dropped")
            .env(CHILD_ENV, "1")
            .stdout(Stdio::null())
            .stderr(writer)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }
}
