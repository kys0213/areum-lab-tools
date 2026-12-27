//! The questions a channel is collecting answers for, as the bot is told about
//! them: which one is its own and can be closed, and which chats the others
//! belong to. An answer that is not a reply may be meant for any of them, and
//! only the bot can tell from what it says.

use crate::common::error::AppError;
use crate::common::store::{AskStore, OpenQuestion};
use crate::common::time::now_rfc3339;

use super::author_role::AuthorRole;

/// Chats named in one mail. Older ones are only counted.
const MAX_LISTED_CHATS: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct OpenQuestions {
    /// The newest open question of the receiving chat.
    mine: Option<String>,
    /// The newest open question of every other chat, newest first.
    others: Vec<OpenQuestion>,
    /// Link prefix shared by the questions: `https://…/<guild>/<channel>`.
    channel_url: String,
}

#[cfg(test)]
pub(super) static NO_OPEN_QUESTIONS: OpenQuestions = OpenQuestions {
    mine: None,
    others: Vec::new(),
    channel_url: String::new(),
};

/// What it takes to hand the message on to another chat of the same bot.
#[derive(Debug, Clone, Copy)]
pub(super) struct HandOver<'a> {
    pub(super) orca_cli: &'a str,
    /// `bot:<name>`.
    pub(super) bot: &'a str,
    pub(super) channel_id: &'a str,
    pub(super) message_id: &'a str,
    pub(super) message_url: &'a str,
    pub(super) author_role: AuthorRole,
}

impl OpenQuestions {
    /// `chat` is the receiving chat, when there already is one. `is_guessed`
    /// is false when the message names its question by itself; then the other
    /// chats have no claim on it.
    pub(super) fn in_channel(
        store: &AskStore,
        guild_id: &str,
        channel_id: &str,
        chat: Option<&str>,
        is_guessed: bool,
    ) -> Result<Self, AppError> {
        let open = store.open_questions(channel_id, &now_rfc3339())?;
        let mut others: Vec<OpenQuestion> = Vec::new();
        let mut mine = None;
        for question in open {
            if chat == Some(question.chat_id.as_str()) {
                mine.get_or_insert(question.question_id);
            } else if is_guessed && others.iter().all(|o| o.chat_id != question.chat_id) {
                others.push(question);
            }
        }
        Ok(Self {
            mine,
            others,
            channel_url: format!("https://discord.com/channels/{guild_id}/{channel_id}"),
        })
    }

    pub(super) fn lines(&self, hand_over: &HandOver<'_>) -> String {
        let mut lines = String::new();
        if !self.others.is_empty() {
            lines.push_str(
                "- 이 채널에는 다른 채팅이 답을 기다리는 질문도 있어요. 이 글이 아래 질문의 답이면 여기서 처리하지 말고 그 채팅에 넘겨 주세요. 어느 질문의 답인지 분명하지 않으면 넘기지 말고 이 글에 답글로 물어 주세요.\n",
            );
            for question in self.others.iter().take(MAX_LISTED_CHATS) {
                lines.push_str(&format!(
                    "\x20 - 질문 {}/{} → 채팅 {}\n",
                    self.channel_url, question.question_id, question.chat_id
                ));
            }
            if self.others.len() > MAX_LISTED_CHATS {
                lines.push_str(&format!(
                    "\x20 - 더 오래된 질문의 채팅 {}개는 적지 않았어요.\n",
                    self.others.len() - MAX_LISTED_CHATS
                ));
            }
            lines.push_str(&format!(
                "\x20 - 넘기는 명령(`<채팅 ID>`만 바꿔 주세요): `{}`\n",
                hand_over.command()
            ));
        }
        if let Some(question) = &self.mine {
            lines.push_str(&format!(
                "- 이 채팅의 질문에 답을 다 받았으면 `discord --json unlisten {question}`로 채널 글 받기를 끝내 주세요. 답글과 스레드의 글은 계속 와요.\n"
            ));
        }
        lines
    }
}

impl HandOver<'_> {
    /// One shell line. Nothing the author wrote goes into it; the receiving
    /// chat reads the message itself.
    fn command(&self) -> String {
        let body = format!(
            "다른 채팅에서 넘긴 Discord 글이에요. 이 채팅의 질문에 온 답인지 확인해 주세요.\n\
             - 링크: {url}\n\
             - 글 읽기: discord --json read {channel} --after $(({message} - 1)) --limit 1\n\
             - 작성자: {role}\n\
             - 이미 한 번 넘긴 글이에요. 다시 다른 채팅에 넘기지 마세요. 이 채팅의 질문에 온 답이 아니면 어느 질문의 답인지 답글로 물어 주세요.\n\
             - 되돌리기 어려운 일은 이 글을 승인으로 보지 말고 답글로 먼저 확인해 주세요.\n\
             - 답장: discord --json send {channel} --reply-to {message} --orca-chat \"$ORCA_AGENT_SESSION_ID\" --listen-for 0 \"<답장>\"",
            url = self.message_url,
            channel = self.channel_id,
            message = self.message_id,
            role = match self.author_role {
                AuthorRole::Decider => "결정할 수 있는 사람",
                AuthorRole::Other => "결정할 수 있는 사람이 아님. 의견으로만 참고해 주세요",
            },
        );
        format!(
            "{cli} orchestration send --from {bot} --to {bot} --chat <채팅 ID> --type handoff --subject 'Discord 답 넘김' --body {body}",
            cli = shell_quoted(self.orca_cli),
            bot = shell_quoted(self.bot),
            body = shell_quoted_on_one_line(&body),
        )
    }
}

fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `$'…'`, where line breaks are written as `\n`.
fn shell_quoted_on_one_line(text: &str) -> String {
    let escaped = text
        .replace('\\', r"\\")
        .replace('\'', r"\'")
        .replace('\n', r"\n");
    format!("$'{escaped}'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::time::rfc3339_after_secs;

    const HAND_OVER: HandOver<'static> = HandOver {
        orca_cli: "/Applications/My Orca.app/orca",
        bot: "bot:it's",
        channel_id: "333",
        message_id: "444",
        message_url: "https://discord.com/channels/1/333/444",
        author_role: AuthorRole::Decider,
    };

    /// Questions `10`, `11`, … asked by `chats` in this order.
    fn asked_by(chats: &[&str]) -> AskStore {
        let store = AskStore::open_in_memory().unwrap();
        for (i, chat) in chats.iter().enumerate() {
            let question = (10 + i).to_string();
            store
                .set_thread_chat(&question, chat, &now_rfc3339())
                .unwrap();
            store
                .listen_in_channel("c1", &question, &rfc3339_after_secs(60))
                .unwrap();
        }
        store
    }

    fn lines(store: &AskStore, chat: Option<&str>, is_guessed: bool) -> String {
        OpenQuestions::in_channel(store, "1", "c1", chat, is_guessed)
            .unwrap()
            .lines(&HAND_OVER)
    }

    #[test]
    fn one_open_question_is_only_told_how_to_close_it() {
        let text = lines(&asked_by(&["chat-a", "chat-a"]), Some("chat-a"), true);
        assert!(text.contains("discord --json unlisten 11`"), "{text}");
        assert!(!text.contains("다른 채팅"), "{text}");
    }

    #[test]
    fn every_other_chat_is_listed_once_by_its_newest_question() {
        let store = asked_by(&["chat-b", "chat-c", "chat-b", "chat-a"]);
        let text = lines(&store, Some("chat-a"), true);
        assert!(text.contains("/1/c1/12 → 채팅 chat-b"), "{text}");
        assert!(text.contains("/1/c1/11 → 채팅 chat-c"), "{text}");
        assert_eq!(text.matches("→ 채팅").count(), 2, "{text}");
    }

    #[test]
    fn long_lists_are_cut_and_counted() {
        let chats: Vec<String> = (0..8).map(|i| format!("chat-{i}")).collect();
        let chats: Vec<&str> = chats.iter().map(String::as_str).collect();
        let text = lines(&asked_by(&chats), Some("chat-7"), true);
        assert_eq!(text.matches("→ 채팅").count(), MAX_LISTED_CHATS, "{text}");
        assert!(text.contains("채팅 2개는"), "{text}");
        assert!(!text.contains("chat-0"), "{text}");
    }

    #[test]
    fn message_that_names_its_question_is_not_offered_to_other_chats() {
        let text = lines(&asked_by(&["chat-b", "chat-a"]), Some("chat-a"), false);
        assert!(!text.contains("chat-b"), "{text}");
        assert!(text.contains("unlisten 11"), "{text}");
    }

    /// Runs the command as the bot would, with `printf` standing in for orca.
    #[test]
    fn hand_over_command_survives_the_shell_and_forbids_a_second_one() {
        let command = HandOver {
            orca_cli: "printf",
            ..HAND_OVER
        }
        .command();
        assert_eq!(command.lines().count(), 1, "{command}");
        let script = command
            .replace("'printf' orchestration", "printf '%s|' orchestration")
            .replace("<채팅 ID>", "chat-b");

        let output = std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap();

        let args = String::from_utf8(output.stdout).unwrap();
        assert!(
            args.contains("|--from|bot:it's|--to|bot:it's|--chat|chat-b|"),
            "{args}"
        );
        assert!(
            args.contains("\n- 링크: https://discord.com/channels/1/333/444\n"),
            "{args}"
        );
        assert!(args.contains("--after $((444 - 1))"), "{args}");
        assert!(
            args.contains("\"$ORCA_AGENT_SESSION_ID\" --listen-for 0"),
            "{args}"
        );
        assert!(args.contains("다시 다른 채팅에 넘기지 마세요"), "{args}");
        assert!(args.contains("작성자: 결정할 수 있는 사람\n"), "{args}");
    }
}
