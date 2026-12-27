//! The time in a Discord id: the milliseconds since Discord's own epoch,
//! followed by 22 other bits.

use crate::common::error::{AppError, ErrorKind};
use crate::common::time::format_epoch_secs;

const DISCORD_EPOCH_SECS: u64 = 1_420_070_400;

/// The smallest id something made at `epoch_secs` could have.
pub(super) fn id_at(epoch_secs: u64) -> String {
    ((epoch_secs.saturating_sub(DISCORD_EPOCH_SECS) * 1000) << 22).to_string()
}

/// When `id` was made, as RFC3339 in UTC.
pub(super) fn time_of(id: &str) -> Result<String, AppError> {
    let id: u64 = id
        .parse()
        .map_err(|_| AppError::new(ErrorKind::Api, format!("{id:?} is not a Discord id")))?;
    Ok(format_epoch_secs((id >> 22) / 1000 + DISCORD_EPOCH_SECS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_tells_when_it_was_made() {
        // The example of the Discord documentation.
        assert_eq!(
            time_of("175928847299117063").unwrap(),
            "2016-04-30T11:18:25Z"
        );
        assert_eq!(
            time_of(&id_at(1_700_000_000)).unwrap(),
            "2023-11-14T22:13:20Z"
        );
        assert!(time_of("int1").is_err());
    }
}
