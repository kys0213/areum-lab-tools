//! Message detection settings, validated once when the daemon starts.

use std::collections::HashSet;

use crate::common::config::{Config, resolve_channel};
use crate::common::error::{AppError, ErrorKind};

use super::orca_forward::OrcaForward;
use super::workdir::Workdirs;

/// Validated message-trigger settings derived from config. Exists only when
/// `on_message` or `on_message_orca` is configured — absence of both is how
/// the feature is disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MessageTriggerSettings {
    pub(super) issue_channels: HashSet<String>,
    pub(super) trigger_bots: HashSet<String>,
    pub(super) hook: Option<HookTarget>,
    pub(super) orca: Option<OrcaForward>,
    pub(super) ack_reaction: Option<String>,
}

/// `on_message` argv and where it runs. Workdirs belong to the hook only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HookTarget {
    pub(super) argv: Vec<String>,
    pub(super) workdirs: Workdirs,
}

impl MessageTriggerSettings {
    /// `Ok(None)` when neither `on_message` nor `on_message_orca` is set
    /// (feature off). Issue-channel aliases resolve through `channels` the
    /// same way `send`/`read` do. An empty `on_message` array, an
    /// `on_message` without any working directory setting, or an invalid
    /// `on_message_orca` cannot be executed, so each fails fast, as does a
    /// `trigger_bots` entry that is not a numeric user id.
    pub(crate) fn from_config(config: &Config) -> Result<Option<Self>, AppError> {
        if config.on_message.is_none() && config.on_message_orca.is_none() {
            return Ok(None);
        }
        if let Some(bad) = config
            .trigger_bots
            .iter()
            .find(|id| id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(AppError::new(
                ErrorKind::Config,
                format!("trigger_bots entries must be numeric bot user ids, got {bad:?}"),
            ));
        }
        if config
            .ack_reaction
            .as_deref()
            .is_some_and(|emoji| emoji.trim().is_empty())
        {
            return Err(AppError::new(
                ErrorKind::Config,
                "ack_reaction must be an emoji (e.g. \"👀\") or omitted",
            ));
        }
        let issue_channels = config
            .issue_channels
            .iter()
            .map(|entry| resolve_channel(entry, &config.channels))
            .collect();
        let hook = config
            .on_message
            .as_deref()
            .map(|argv| HookTarget::from_config(argv, config))
            .transpose()?;
        let orca = config
            .on_message_orca
            .as_ref()
            .map(|orca| OrcaForward::from_config(orca, &config.channels))
            .transpose()?;
        Ok(Some(Self {
            issue_channels,
            trigger_bots: config.trigger_bots.iter().cloned().collect(),
            hook,
            orca,
            ack_reaction: config.ack_reaction.clone(),
        }))
    }
}

impl HookTarget {
    fn from_config(argv: &[String], config: &Config) -> Result<Self, AppError> {
        if argv.is_empty() {
            return Err(AppError::new(
                ErrorKind::Config,
                "on_message must be a non-empty argv array, e.g. [\"/path/to/command\"]",
            ));
        }
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let workdirs = Workdirs::from_config(config, home.as_deref())?;
        Ok(Self {
            argv: argv.to_vec(),
            workdirs,
        })
    }
}
