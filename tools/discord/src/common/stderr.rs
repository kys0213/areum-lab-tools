//! Diagnostics that must not end the process. `eprintln!` panics when stderr
//! cannot be written, and a background daemon's stderr is a file.

use std::io::Write;

pub(crate) fn print_line(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{line}");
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
