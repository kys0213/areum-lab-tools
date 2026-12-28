//! What the Orca forward needs from anything it can send: the conversation it
//! continues, and the words of the mail.

/// Which Orca chat a send goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OrcaChat<'a> {
    New,
    Existing(&'a str),
}

impl OrcaChat<'_> {
    /// The id as the bot is to write it in a command.
    pub(super) fn shown(&self) -> &str {
        match self {
            // Orca sets it in the shells of a chat.
            OrcaChat::New => "\"$ORCA_AGENT_SESSION_ID\"",
            OrcaChat::Existing(id) => id,
        }
    }
}

pub(super) trait OrcaMail {
    /// The `thread_chats` key whose chat takes the mail.
    fn conversation_key(&self) -> &str;

    /// The chat recorded for that conversation.
    fn recorded_chat(&self) -> Option<&str>;

    /// Names the mail in Orca's request record, so that a repeated send is not
    /// delivered twice.
    fn request_key(&self) -> &str;

    fn subject(&self, channel_label: &dyn Fn(&str) -> String) -> String;

    /// `orca_cli` and `bot` (`bot:<name>`) go into commands the bot may run.
    fn body(&self, chat: OrcaChat<'_>, orca_cli: &str, bot: &str) -> String;

    /// The id to record the chat under besides the conversation, so replies to
    /// it stay in the chat.
    fn link_id(&self) -> Option<&str>;
}
