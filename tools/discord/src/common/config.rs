use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::common::error::{AppError, ErrorKind};

/// On-disk config at `~/.areum/discord/config.json`. Every field is optional.
/// `skip_serializing_if` keeps a fresh `init` write minimal (`{"token":"..."}`)
/// rather than always emitting empty collections.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub channels: HashMap<String, String>,
    /// Channel ids or `channels` aliases whose top-level posts trigger
    /// `on_message` without a bot mention.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issue_channels: Vec<String>,
    /// argv the daemon runs (no shell) per detected message; absent disables
    /// message detection entirely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_message: Option<Vec<String>>,
    /// Orca bot that also receives each detected message, independent of
    /// `on_message`. Either one enables message detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_message_orca: Option<OrcaForwardConfig>,
    /// Channel id or `channels` alias -> directory `on_message` runs in.
    /// Absolute or `~/`-prefixed.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub workdirs: HashMap<String, String>,
    /// Numeric user ids of the people whose messages can settle a question.
    /// Everyone else's messages are passed on as opinions; empty means all are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_user_ids: Vec<String>,
    /// A likely misspelling of `decision_user_ids`. Unknown keys are ignored,
    /// and this one would silently turn every decision into an opinion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_user_id: Option<serde_json::Value>,
    /// Numeric user ids of bots (this bot included) whose messages go through
    /// the same trigger filter as a person's. Empty keeps every bot ignored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trigger_bots: Vec<String>,
    /// Emoji the daemon reacts with on each detected message (unicode, or a
    /// custom emoji as `name:id`). Absent means no reaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_reaction: Option<String>,
    /// Directory for channels without a `workdirs` entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workdir: Option<String>,
    /// Keys this version does not know, kept so that `init --force` does not
    /// drop them.
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

impl Config {
    /// Ids of every channel the config names (`channels`, `issue_channels`,
    /// `workdirs`): message detection listens to these and their threads only.
    pub(crate) fn listed_channels(&self) -> ListedChannels {
        let ids = self
            .channels
            .values()
            .cloned()
            .chain(
                self.issue_channels
                    .iter()
                    .chain(self.workdirs.keys())
                    .map(|entry| resolve_channel(entry, &self.channels)),
            )
            .collect();
        ListedChannels(ids)
    }

    /// Ids of `issue_channels`, with aliases resolved.
    pub(crate) fn issue_channel_ids(&self) -> HashSet<String> {
        self.issue_channels
            .iter()
            .map(|entry| resolve_channel(entry, &self.channels))
            .collect()
    }

    /// Names the unknown keys, so a misspelled one does not go unnoticed. Not
    /// an error: a config written for another version must still start. The
    /// values may be secrets and are left out.
    pub(crate) fn unknown_keys_warning(&self) -> Option<String> {
        if self.unknown.is_empty() {
            return None;
        }
        let keys: Vec<_> = self.unknown.keys().map(String::as_str).collect();
        Some(format!(
            "unknown config keys are ignored: {}",
            keys.join(", ")
        ))
    }
}

/// The one rule for where the daemon listens, shared with `send --orca-chat`
/// so a question is only posted where its answers are heard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListedChannels(HashSet<String>);

impl ListedChannels {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// `thread_parent` is the channel a thread belongs to; `None` when
    /// `channel_id` is not a thread. Either one being listed is enough.
    pub(crate) fn hears(&self, channel_id: &str, thread_parent: Option<&str>) -> bool {
        self.0.contains(channel_id) || thread_parent.is_some_and(|parent| self.0.contains(parent))
    }
}

/// `on_message_orca`: which local `orca` CLI to run and which bot to hand
/// detected messages to. Both are required so a typo fails at parse time.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OrcaForwardConfig {
    pub cli: String,
    pub bot: String,
}

/// Resolves the bot token by precedence: flag > env > config. Fails fast when
/// none is present rather than proceeding token-less.
pub fn resolve_token(
    flag: Option<&str>,
    env: Option<&str>,
    config_token: Option<&str>,
) -> Result<String, AppError> {
    flag.or(env)
        .or(config_token)
        .map(str::to_owned)
        .ok_or_else(|| {
            AppError::new(
                ErrorKind::Config,
                "no bot token: set --token, export DISCORD_BOT_TOKEN, or create \
                 ~/.areum/discord/config.json (chmod 600) with {\"token\":\"...\"}",
            )
        })
}

/// Substitutes a config alias with its channel id; passes an unknown value
/// through unchanged (treated as a raw channel id).
pub fn resolve_channel(input: &str, channels: &HashMap<String, String>) -> String {
    channels
        .get(input)
        .cloned()
        .unwrap_or_else(|| input.to_owned())
}

/// Parses config JSON, failing fast on malformed input.
pub fn parse_config(json: &str) -> Result<Config, AppError> {
    serde_json::from_str(json)
        .map_err(|e| AppError::new(ErrorKind::Config, format!("failed to parse config: {e}")))
}

fn home_dir() -> Result<PathBuf, AppError> {
    std::env::var("HOME").map(PathBuf::from).map_err(|_| {
        AppError::new(
            ErrorKind::Config,
            "HOME is not set; cannot locate ~/.areum/discord/config.json",
        )
    })
}

pub fn default_config_path() -> Result<PathBuf, AppError> {
    Ok(home_dir()?.join(".areum/discord/config.json"))
}

/// Shared SQLite store path — the CLI's future `ask` command and the daemon
/// both open this same file (spec §2).
pub fn default_db_path() -> Result<PathBuf, AppError> {
    Ok(home_dir()?.join(".areum/discord/discord.db"))
}

/// Daemon pidfile path — the CLI checks it to detect a running daemon and to
/// signal it on stop.
pub fn default_pid_path() -> Result<PathBuf, AppError> {
    Ok(home_dir()?.join(".areum/discord/daemon.pid"))
}

/// Loads the config file if it exists. A missing file is not an error (the
/// token may come from flag/env). This tool never creates the file.
pub fn load_config(path: &Path) -> Result<Option<Config>, AppError> {
    match std::fs::read_to_string(path) {
        Ok(contents) => {
            warn_if_insecure_permissions(path);
            Ok(Some(parse_config(&contents)?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AppError::new(
            ErrorKind::Config,
            format!("failed to read config {}: {e}", path.display()),
        )),
    }
}

/// Writes `config` to `path` as compact JSON, creating the parent directory
/// (mode 700) if it doesn't exist and setting the file to mode 600. `init` is
/// the only caller — this tool never creates config implicitly otherwise.
pub fn write_config_file(path: &Path, config: &Config) -> Result<(), AppError> {
    let contents = serde_json::to_string(config).map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to serialize config: {e}"),
        )
    })?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            AppError::new(
                ErrorKind::Internal,
                format!(
                    "failed to create config directory {}: {e}",
                    parent.display()
                ),
            )
        })?;
        set_dir_permissions_700(parent)?;
    }

    std::fs::write(path, &contents).map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to write config {}: {e}", path.display()),
        )
    })?;
    set_file_permissions_600(path)?;
    Ok(())
}

#[cfg(unix)]
fn set_dir_permissions_700(path: &Path) -> Result<(), AppError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to set permissions on {}: {e}", path.display()),
        )
    })
}

#[cfg(not(unix))]
fn set_dir_permissions_700(_path: &Path) -> Result<(), AppError> {
    Ok(())
}

#[cfg(unix)]
fn set_file_permissions_600(path: &Path) -> Result<(), AppError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to set permissions on {}: {e}", path.display()),
        )
    })
}

#[cfg(not(unix))]
fn set_file_permissions_600(_path: &Path) -> Result<(), AppError> {
    Ok(())
}

#[cfg(unix)]
fn warn_if_insecure_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            super::stderr::print_line(format_args!(
                "warning: config {} is mode {mode:o}, expected 600 (run: chmod 600 {})",
                path.display(),
                path.display()
            ));
        }
    }
}

#[cfg(not(unix))]
fn warn_if_insecure_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn channels() -> HashMap<String, String> {
        HashMap::from([("general".to_owned(), "111".to_owned())])
    }

    #[test]
    fn token_prefers_flag_over_env_and_config() {
        let token = resolve_token(Some("flag"), Some("env"), Some("cfg")).unwrap();
        assert_eq!(token, "flag");
    }

    #[test]
    fn token_prefers_env_over_config() {
        let token = resolve_token(None, Some("env"), Some("cfg")).unwrap();
        assert_eq!(token, "env");
    }

    #[test]
    fn token_falls_back_to_config() {
        let token = resolve_token(None, None, Some("cfg")).unwrap();
        assert_eq!(token, "cfg");
    }

    #[test]
    fn token_absent_is_config_error() {
        let err = resolve_token(None, None, None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn channel_alias_is_substituted() {
        assert_eq!(resolve_channel("general", &channels()), "111");
    }

    #[test]
    fn channel_unknown_passes_through_as_raw_id() {
        assert_eq!(resolve_channel("999", &channels()), "999");
    }

    #[test]
    fn parse_config_reads_both_fields() {
        let cfg = parse_config(r#"{"token":"t","channels":{"a":"1"}}"#).unwrap();
        assert_eq!(cfg.token.as_deref(), Some("t"));
        assert_eq!(cfg.channels.get("a").map(String::as_str), Some("1"));
    }

    #[test]
    fn parse_config_allows_empty_object() {
        let cfg = parse_config("{}").unwrap();
        assert!(cfg.token.is_none());
        assert!(cfg.channels.is_empty());
    }

    #[test]
    fn parse_config_without_trigger_fields_leaves_them_empty() {
        let cfg = parse_config(r#"{"token":"t","channels":{"a":"1"}}"#).unwrap();
        assert!(cfg.issue_channels.is_empty());
        assert!(cfg.on_message.is_none());
    }

    #[test]
    fn parse_config_reads_trigger_fields() {
        let cfg = parse_config(
            r#"{"token":"t","issue_channels":["issues","222"],"on_message":["/bin/run","--x"]}"#,
        )
        .unwrap();
        assert_eq!(cfg.issue_channels, vec!["issues", "222"]);
        assert_eq!(
            cfg.on_message,
            Some(vec!["/bin/run".to_owned(), "--x".to_owned()])
        );
    }

    #[test]
    fn parse_config_reads_workdir_fields() {
        let cfg = parse_config(
            r#"{"workdirs":{"issues":"/srv/a","333":"~/b"},"default_workdir":"/srv/default"}"#,
        )
        .unwrap();
        assert_eq!(
            cfg.workdirs.get("issues").map(String::as_str),
            Some("/srv/a")
        );
        assert_eq!(cfg.workdirs.get("333").map(String::as_str), Some("~/b"));
        assert_eq!(cfg.default_workdir.as_deref(), Some("/srv/default"));
    }

    #[test]
    fn parse_config_without_workdir_fields_leaves_them_empty() {
        let cfg = parse_config(r#"{"token":"t","on_message":["/bin/run"]}"#).unwrap();
        assert!(cfg.workdirs.is_empty());
        assert!(cfg.default_workdir.is_none());
    }

    #[test]
    fn parse_config_reads_on_message_orca() {
        let cfg = parse_config(
            r#"{"on_message_orca":{"cli":"/Applications/Orca.app/bin/orca","bot":"요라"}}"#,
        )
        .unwrap();
        let orca = cfg.on_message_orca.expect("on_message_orca is set");
        assert_eq!(orca.cli, "/Applications/Orca.app/bin/orca");
        assert_eq!(orca.bot, "요라");
    }

    #[test]
    fn parse_config_without_on_message_orca_leaves_it_empty() {
        let cfg = parse_config(r#"{"token":"t","on_message":["/bin/run"]}"#).unwrap();
        assert!(cfg.on_message_orca.is_none());
    }

    #[test]
    fn parse_config_rejects_on_message_orca_without_bot() {
        let err = parse_config(r#"{"on_message_orca":{"cli":"/bin/orca"}}"#).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn parse_config_reads_trigger_bots() {
        let cfg = parse_config(r#"{"trigger_bots":["123","456"]}"#).unwrap();
        assert_eq!(cfg.trigger_bots, vec!["123", "456"]);
    }

    #[test]
    fn parse_config_without_trigger_bots_leaves_it_empty() {
        let cfg = parse_config(r#"{"token":"t"}"#).unwrap();
        assert!(cfg.trigger_bots.is_empty());
    }

    #[test]
    fn unknown_keys_are_named_without_their_values_and_kept() {
        let cfg = parse_config(r#"{"token":"t","decision_users_ids":["s3cret"],"x":1}"#).unwrap();
        let warning = cfg.unknown_keys_warning().unwrap();
        assert!(warning.contains("decision_users_ids, x"), "{warning}");
        assert!(!warning.contains("s3cret"), "{warning}");
        let written = serde_json::to_string(&cfg).unwrap();
        assert!(written.contains("decision_users_ids"), "{written}");
        assert_eq!(parse_config("{}").unwrap().unknown_keys_warning(), None);
    }

    #[test]
    fn every_key_of_the_first_message_detection_version_is_known() {
        let cfg = parse_config(
            r#"{"token":"t","channels":{},"issue_channels":[],"on_message":["x"],
                "on_message_orca":{"cli":"/o","bot":"b"},"workdirs":{},"trigger_bots":[],
                "ack_reaction":"x","default_workdir":"/"}"#,
        )
        .unwrap();
        assert_eq!(cfg.unknown_keys_warning(), None);
    }

    #[test]
    fn parse_config_rejects_malformed_json() {
        let err = parse_config("{not json").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn load_config_missing_file_returns_none_not_error() {
        // Unique path under the OS temp dir that is guaranteed not to exist;
        // a missing config file is a valid state (token may come from flag/env).
        let path = std::env::temp_dir().join(format!(
            "areum-discord-missing-config-{}.json",
            std::process::id()
        ));
        assert!(!path.exists());

        let result = load_config(&path).unwrap();
        assert!(result.is_none());
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "areum-discord-config-test-{}-{label}",
            std::process::id()
        ))
    }

    #[test]
    fn serialize_config_omits_empty_channels() {
        let cfg = Config {
            token: Some("t".to_owned()),
            channels: HashMap::new(),
            ..Default::default()
        };
        assert_eq!(serde_json::to_string(&cfg).unwrap(), r#"{"token":"t"}"#);
    }

    #[test]
    fn serialize_config_includes_non_empty_channels() {
        let cfg = Config {
            token: Some("t".to_owned()),
            channels: channels(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&cfg).unwrap(),
            r#"{"token":"t","channels":{"general":"111"}}"#
        );
    }

    #[test]
    fn write_config_file_creates_parent_dir_and_writes_minimal_json() {
        let dir = unique_temp_dir("write-fresh");
        let path = dir.join("config.json");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!dir.exists());

        let cfg = Config {
            token: Some("mytoken".to_owned()),
            channels: HashMap::new(),
            ..Default::default()
        };
        write_config_file(&path, &cfg).unwrap();

        let contents = std::fs::read_to_string(&path).unwrap();
        assert_eq!(contents, r#"{"token":"mytoken"}"#);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn write_config_file_sets_dir_700_and_file_600() {
        use std::os::unix::fs::PermissionsExt;

        let dir = unique_temp_dir("write-perms");
        let path = dir.join("config.json");
        let _ = std::fs::remove_dir_all(&dir);

        let cfg = Config {
            token: Some("mytoken".to_owned()),
            channels: HashMap::new(),
            ..Default::default()
        };
        write_config_file(&path, &cfg).unwrap();

        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);

        std::fs::remove_dir_all(&dir).ok();
    }
}
