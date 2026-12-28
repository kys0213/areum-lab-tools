//! The questions people may be answering in a channel or thread, as the bot is
//! told about them: which one is its own and can be closed, and which chats the
//! others belong to. An answer that is not a reply may be meant for any of them, and
//! only the bot can tell from what it says.

use crate::common::error::AppError;
use crate::common::store::{AskStore, OpenQuestion};
use crate::common::time::now_rfc3339;

use super::answer_end::AnswerEnd;
use super::author_role::AuthorRole;
use super::incoming_message::{IncomingMessage, url_in_channel};
use super::orca_mail::OrcaChat;
use super::reply_guidance::Reply;

/// Chats, and questions of the receiving chat, named in one mail. Older ones
/// are only counted.
const MAX_LISTED: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct OpenQuestions {
    /// The questions of the receiving chat that take plain messages, newest
    /// first.
    mine: Vec<String>,
    /// How many of the receiving chat took plain messages when the message was
    /// written.
    mine_then: usize,
    /// The newest open question of every other chat, newest first.
    others: Vec<OtherQuestion>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OtherQuestion {
    url: String,
    chat_id: String,
}

#[cfg(test)]
pub(super) static NO_OPEN_QUESTIONS: OpenQuestions = OpenQuestions {
    mine: Vec::new(),
    mine_then: 0,
    others: Vec::new(),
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
    pub(super) answer_end: &'a AnswerEnd,
}

impl OpenQuestions {
    /// The questions asked in `places` (channels or threads) before `message`.
    /// `chat` is the chat that receives it, `None` for a new one.
    pub(super) fn in_places(
        store: &AskStore,
        message: &IncomingMessage,
        places: &[&str],
        chat: Option<&str>,
    ) -> Result<Self, AppError> {
        let mut found = Self::default();
        for place in places {
            let mut asked = store.open_questions(place, &message.timestamp, &message.id)?;
            asked.retain(|question| !question.is_answer);
            // A place that is a thread: its own chat waits for answers too.
            if let Some(thread_chat) = store.thread_chat_at(place, &message.timestamp)? {
                asked.push(OpenQuestion {
                    question_id: (*place).to_owned(),
                    chat_id: thread_chat,
                    takes_plain: false,
                    is_answer: false,
                });
            }
            let is_mine = |question: &&OpenQuestion| {
                question.takes_plain && chat == Some(question.chat_id.as_str())
            };
            found.mine_then += asked.iter().filter(is_mine).count();
            for question in asked {
                if chat != Some(question.chat_id.as_str())
                    && found.others.iter().all(|o| o.chat_id != question.chat_id)
                {
                    found.others.push(OtherQuestion {
                        url: url_in_channel(message, place, &question.question_id),
                        chat_id: question.chat_id,
                    });
                }
            }
            let still_open = store.open_questions(place, &now_rfc3339(), &message.id)?;
            found.mine.extend(
                still_open
                    .into_iter()
                    .filter(|question| is_mine(&question))
                    .map(|question| question.question_id),
            );
        }
        Ok(found)
    }

    /// For a message that names its question by itself.
    pub(super) fn forget_other_chats(&mut self) {
        self.others.clear();
    }

    /// Whether a message without a reply could answer more than one question of
    /// the receiving chat.
    pub(super) fn had_several_of_mine(&self) -> bool {
        self.mine_then > 1
    }

    pub(super) fn has_other_chats(&self) -> bool {
        !self.others.is_empty()
    }

    pub(super) fn lines(&self, hand_over: &HandOver<'_>) -> String {
        let mut lines = String::new();
        if self.has_other_chats() {
            lines.push_str(
                "- 같은 곳에 다른 채팅이 답을 기다리는 질문도 있어요. 이 글이 아래 질문의 답이면 여기서 처리하지 말고 그 채팅에 넘겨 주세요. 어느 질문의 답인지 분명하지 않으면 넘기지 말고 이 글에 답글로 물어 주세요.\n",
            );
            for question in self.others.iter().take(MAX_LISTED) {
                lines.push_str(&format!(
                    "\x20 - 질문 {} → 채팅 {}\n",
                    question.url, question.chat_id
                ));
            }
            if self.others.len() > MAX_LISTED {
                lines.push_str(&format!(
                    "\x20 - 더 오래된 질문의 채팅 {}개는 적지 않았어요.\n",
                    self.others.len() - MAX_LISTED
                ));
            }
            lines.push_str(&format!(
                "\x20 - 넘기는 명령(`<채팅 ID>`만 바꿔 주세요): `{}`\n",
                hand_over.command()
            ));
        }
        if let Some((newest, older)) = self.mine.split_first() {
            lines.push_str(&format!(
                "- 이 채팅의 질문에 답을 다 받았으면 `discord --json unlisten {newest}`로 그냥 쓴 글 받기를 끝내 주세요. 답글과 스레드의 글은 계속 와요.\n"
            ));
            if !older.is_empty() {
                let listed = &older[..older.len().min(MAX_LISTED)];
                lines.push_str(&format!(
                    "\x20 - 이 채팅의 질문 {}개가 더 답을 받는 중이에요. 답을 다 받은 질문마다 따로 끝내 주세요. 질문의 ID(최대 {MAX_LISTED}개): {}\n",
                    older.len(),
                    listed.join(", ")
                ));
            }
        }
        lines
    }
}

impl HandOver<'_> {
    /// One shell line. Nothing the author wrote goes into it; the receiving
    /// chat reads the message itself.
    fn command(&self) -> String {
        let reply = Reply {
            channel_id: self.channel_id,
            message_id: self.message_id,
            chat: OrcaChat::New,
            answer_end: self.answer_end,
        };
        let body = format!(
            "다른 채팅에서 넘긴 Discord 글이에요. 이 채팅의 질문에 온 답인지 확인해 주세요.\n\
             - 링크: {url}\n\
             - 글 읽기: discord --json read {channel} --after $(({message} - 1)) --limit 1\n\
             - 작성자: {role}\n\
             - 이미 한 번 넘긴 글이에요. 다시 다른 채팅에 넘기지 마세요. 이 채팅의 질문에 온 답이 아니면 어느 질문의 답인지 답글로 물어 주세요.\n\
             - 되돌리기 어려운 일은 이 글을 승인으로 보지 말고 답글로 먼저 확인해 주세요.\n\
             - 답장: 이 채팅에서 직접, 아래 두 명령 가운데 하나만 실행하세요. <답장> 줄만 답으로 바꾸세요.\n\
             - 답장에 묻거나 확인받는 말이 있을 때:\n{asking}\
             - 답만 할 때:\n{answering}",
            url = self.message_url,
            channel = self.channel_id,
            message = self.message_id,
            asking = reply.asking(),
            answering = reply.answering(),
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

    static END: AnswerEnd = AnswerEnd::fixed(String::new());
    const HAND_OVER: HandOver<'static> = HandOver {
        orca_cli: "/Applications/My Orca.app/orca",
        bot: "bot:it's",
        channel_id: "333",
        message_id: "444",
        message_url: "https://discord.com/channels/1/333/444",
        author_role: AuthorRole::Decider,
        answer_end: &END,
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

    fn written_now() -> IncomingMessage {
        serde_json::from_value(serde_json::json!({
            "id": "444", "channel_id": "c1", "guild_id": "1", "type": 0, "content": "",
            "author": {"id": "11", "username": "alice"}, "timestamp": now_rfc3339(),
        }))
        .unwrap()
    }

    fn lines(store: &AskStore, chat: Option<&str>) -> String {
        OpenQuestions::in_places(store, &written_now(), &["c1"], chat)
            .unwrap()
            .lines(&HAND_OVER)
    }

    #[test]
    fn own_questions_are_told_how_to_close_them() {
        let one = lines(&asked_by(&["chat-a"]), Some("chat-a"));
        assert!(one.contains("discord --json unlisten 10`"), "{one}");
        assert!(!one.contains("더 답을 받는 중"), "{one}");
        assert!(!one.contains("다른 채팅"), "{one}");

        let three = lines(&asked_by(&["chat-a"; 3]), Some("chat-a"));
        assert!(three.contains("discord --json unlisten 12`"), "{three}");
        assert!(three.contains("질문 2개가 더"), "{three}");
        assert!(three.contains(": 11, 10\n"), "{three}");
    }

    #[test]
    fn own_question_that_takes_only_replies_is_not_offered_for_closing() {
        let store = asked_by(&["chat-a"]);
        store
            .set_thread_chat("11", "chat-a", &now_rfc3339())
            .unwrap();
        store
            .note_question("c1", "11", &rfc3339_after_secs(60), None)
            .unwrap();

        let text = lines(&store, Some("chat-a"));

        assert!(text.contains("discord --json unlisten 10`"), "{text}");
        assert!(!text.contains("11"), "{text}");
    }

    #[test]
    fn finished_questions_are_not_listed() {
        let store = asked_by(&["chat-b", "chat-c", "chat-a"]);
        store.close_question("10").unwrap();
        store
            .listen_in_channel("c1", "11", "2020-01-01T00:00:00Z")
            .unwrap();
        let text = lines(&store, Some("chat-a"));
        assert!(!text.contains("다른 채팅"), "{text}");
    }

    #[test]
    fn every_other_chat_is_listed_once_by_its_newest_question() {
        let store = asked_by(&["chat-b", "chat-c", "chat-b", "chat-a"]);
        let text = lines(&store, Some("chat-a"));
        assert!(text.contains("/1/c1/12 → 채팅 chat-b"), "{text}");
        assert!(text.contains("/1/c1/11 → 채팅 chat-c"), "{text}");
        assert_eq!(text.matches("→ 채팅").count(), 2, "{text}");
    }

    #[test]
    fn long_lists_are_cut_and_counted() {
        let chats: Vec<String> = (0..8).map(|i| format!("chat-{i}")).collect();
        let chats: Vec<&str> = chats.iter().map(String::as_str).collect();
        let text = lines(&asked_by(&chats), Some("chat-7"));
        assert_eq!(text.matches("→ 채팅").count(), MAX_LISTED, "{text}");
        assert!(text.contains("채팅 2개는"), "{text}");
        assert!(!text.contains("chat-0"), "{text}");
    }

    #[test]
    fn message_that_names_its_question_is_not_offered_to_other_chats() {
        let store = asked_by(&["chat-b", "chat-a"]);
        let mut questions =
            OpenQuestions::in_places(&store, &written_now(), &["c1"], Some("chat-a")).unwrap();
        questions.forget_other_chats();
        let text = questions.lines(&HAND_OVER);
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
        assert!(
            args.contains("되돌리기 어려운 일은 이 글을 승인으로 보지 말고"),
            "{args}"
        );
        assert!(args.contains("작성자: 결정할 수 있는 사람\n"), "{args}");
        let end = END.line("444");
        let answer = format!(" <<'{end}'\n<답장>\n{end}\n");
        assert_eq!(args.matches(&answer).count(), 2, "{args}");
    }
}
