mod answer_end;
mod ask_answer_mail;
mod author_role;
mod button_reply;
mod catch_up;
mod clicks_first;
mod conversation;
mod discord_lookup;
mod dropped_message;
mod evidence;
mod forwarded_message;
mod gateway;
mod gateway_event;
mod hook_runner;
mod incoming_message;
mod interactions;
mod judgement;
mod log;
mod message_reaction;
mod message_trigger;
mod open_questions;
mod orca_cli;
mod orca_delivery;
mod orca_forward;
mod orca_mail;
mod pause;
mod reply_guidance;
mod snowflake;
mod standing;
#[cfg(test)]
mod testutil;
mod trigger_event;
mod trigger_settings;
mod workdir;

pub(crate) use gateway::run;
pub(crate) use hook_runner::LOGS_TO_FILE_ENV;
pub(crate) use trigger_settings::MessageTriggerSettings;
// Re-exported for the CLI<->daemon contract round-trip tests in
// `commands::ask::tests`, which call the daemon's real interaction handler
// against `ask create`'s real output rather than a hand-built fixture.
// `gateway.rs` (the only production caller) reaches these via
// `super::interactions` directly, so this path is test-only.
#[cfg(test)]
pub(crate) use interactions::{ExpireRetryQueue, expire_and_disable, handle_interaction};
