//! The line that ends an answer in a reply command. Nobody who writes in Discord
//! can know it, so no text of theirs ends the answer early.

use std::fmt;

use crate::common::error::{AppError, ErrorKind};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct AnswerEnd(String);

impl AnswerEnd {
    pub(super) fn random() -> Result<Self, AppError> {
        let bits = getrandom::u64().map_err(|e| {
            AppError::new(
                ErrorKind::Internal,
                format!("the system gives no random numbers: {e}"),
            )
        })?;
        Ok(Self(format!("{bits:016x}")))
    }

    pub(super) fn line(&self, message_id: &str) -> String {
        format!("REPLY_{message_id}_{}", self.0)
    }

    #[cfg(test)]
    pub(super) const fn fixed(end: String) -> Self {
        Self(end)
    }
}

/// Keeps it out of logs and errors.
impl fmt::Debug for AnswerEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AnswerEnd(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_end_is_new_and_long_and_never_printed() {
        let (one, other) = (AnswerEnd::random().unwrap(), AnswerEnd::random().unwrap());
        assert_ne!(one, other);
        assert_eq!(one.line("444").len(), "REPLY_444_".len() + 16);
        assert_eq!(format!("{one:?}"), "AnswerEnd(..)");
    }
}
