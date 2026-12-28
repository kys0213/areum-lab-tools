//! The commands a mail gives the bot for answering in Discord. The bot runs
//! them as they are: the answer goes in on stdin, where the shell leaves
//! backticks, `$` and quotes in it alone.

use super::answer_end::AnswerEnd;
use super::orca_mail::OrcaChat;

/// Where an answer goes and the chat that gives it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Reply<'a> {
    pub(super) channel_id: &'a str,
    pub(super) message_id: &'a str,
    pub(super) chat: OrcaChat<'a>,
    pub(super) answer_end: &'a AnswerEnd,
}

const RUN_HERE: &str = "이 채팅에서 직접";
const FILL_IN: &str = "`<답장>` 줄만 답으로 바꾸세요. 여러 줄도 돼요.";

impl Reply<'_> {
    /// Takes plain messages as answers, too.
    pub(super) fn asking(&self) -> String {
        self.command("")
    }

    /// Takes only replies.
    pub(super) fn answering(&self) -> String {
        self.command(" --listen-for 0")
    }

    fn command(&self, listening: &str) -> String {
        let Reply {
            channel_id,
            message_id,
            chat,
            answer_end,
        } = self;
        with_answer(
            &format!(
                "discord --json send {channel_id} --reply-to {message_id} --orca-chat {}{listening}",
                chat.shown()
            ),
            &answer_end.line(message_id),
        )
    }

    /// `then`: what becomes of replies to the answer.
    pub(super) fn lines(&self, then: &str) -> String {
        format!(
            "- 답장: {RUN_HERE}, 아래 두 명령 가운데 하나만 실행하세요. {FILL_IN}\n\
             \x20 - 답장에 묻거나 확인받는 말이 있을 때. 사람이 채널에 그냥 쓴 답도 24시간 동안 이 채팅으로 와요(이슈 채널은 빼요).\n\
             {asking}\
             \x20 - 답만 할 때\n\
             {answering}\
             \x20 - {then}\n\
             {troubles}",
            asking = fenced(&self.asking()),
            answering = fenced(&self.answering()),
            troubles = self.troubles(),
        )
    }

    /// In an issue channel, where a plain message is a new issue.
    pub(super) fn lines_in_an_issue_channel(&self) -> String {
        format!(
            "- 답장: {RUN_HERE} 실행하세요. {FILL_IN}\n\
             {answering}\
             \x20 - 이 채널에 그냥 쓴 글은 새 이슈가 되어 새 채팅으로 가요. 이어서 답을 받으려면 사람에게 \"이 글에 답글로 답해 주세요\"라고 답장에 적으세요.\n\
             {troubles}",
            answering = fenced(&self.answering()),
            troubles = self.troubles(),
        )
    }

    fn troubles(&self) -> String {
        format!(
            "\x20 - 2,000자가 넘으면 `--split`을 붙이세요. 오류에 `returned 400`과 `UNKNOWN_MESSAGE`가 함께 있으면 원본이 지워진 거예요. 그때만 `--reply-to {}`를 빼고 다시 보내세요.\n",
            self.message_id
        )
    }
}

/// `command` with the answer on stdin, which ends at the line `end`.
pub(super) fn with_answer(command: &str, end: &str) -> String {
    format!("{command} <<'{end}'\n<답장>\n{end}\n")
}

/// The fence starts the line: an indented closing line would not end the
/// answer.
pub(super) fn fenced(command: &str) -> String {
    format!("```sh\n{command}```\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    static END: AnswerEnd = AnswerEnd::fixed(String::new());
    const REPLY: Reply<'static> = Reply {
        channel_id: "333",
        message_id: "444",
        chat: OrcaChat::Existing("chat-a"),
        answer_end: &END,
    };

    #[test]
    fn lines_tell_what_to_do_when_a_command_does_not_fit() {
        for lines in [REPLY.lines("next"), REPLY.lines_in_an_issue_channel()] {
            assert!(lines.contains("`--split`"), "{lines}");
            assert!(
                lines.contains("`returned 400`과 `UNKNOWN_MESSAGE`가 함께 있으면 원본이 지워진 거예요. 그때만 `--reply-to 444`를 빼고"),
                "{lines}"
            );
            assert!(lines.contains("이 채팅에서 직접"), "{lines}");
        }
    }

    #[test]
    fn only_replies_are_promised_in_an_issue_channel() {
        let lines = REPLY.lines_in_an_issue_channel();
        assert!(lines.contains("이 채널에 그냥 쓴 글은 새 이슈"), "{lines}");
        assert_eq!(lines.matches("discord --json send").count(), 1, "{lines}");
        assert!(!lines.contains("24시간"), "{lines}");
    }
}
