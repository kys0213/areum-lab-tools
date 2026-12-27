# Discord 메시지 트리거 (`on_message`)

상주 데몬(`discord daemon`)이 봇 멘션이나 "이슈 채널"의 새 글을 감지하면, 메시지 정보를 설정한 대상에 넘겨요. 대상은 두 가지이고 함께 쓸 수 있어요.

- `on_message`: 외부 명령을 실행하고 메시지 정보를 JSON 한 줄로 stdin에 넘겨요.
- `on_message_orca`: 같은 컴퓨터의 Orca 봇에게 메시지를 넘겨요. 스레드 하나가 Orca 채팅 하나로 이어져요. 자세한 내용은 [Orca 봇으로 전달](#orca-봇으로-전달-on_message_orca)을 보세요.

- **왜**: Discord에서 봇을 부르면 다른 프로그램(런처 등)이 작업을 시작할 수 있게 하려고요. 게이트웨이 연결은 데몬 하나만 가지므로, 감지도 데몬이 맡아요.
- **CLI가 하는 일**: 메시지를 거르고, 명령을 실행하고, JSON을 넘기는 것까지예요. 명령이 무엇을 하는지는 몰라요.
- 데몬 구조와 `ask` 흐름은 [discord-daemon-hitl.md](discord-daemon-hitl.md)를 보세요.

## 설정

`~/.areum/discord/config.json`에 아래 필드를 더해요.

| 필드 | 형식 | 설명 |
|---|---|---|
| `on_message` | 문자열 배열 (argv) | 메시지마다 실행할 명령. 첫 요소가 실행 파일, 나머지가 인자예요. 셸을 거치지 않아요. 빈 배열은 데몬 시작 시 설정 오류로 끝나요. |
| `on_message_orca` | `{ "cli": "<orca 절대경로>", "bot": "<봇 이름>" }` | 메시지마다 넘길 Orca 봇. **`on_message`와 `on_message_orca`가 둘 다 없으면 감지 기능이 꺼져요.** |
| `channels` | `{ "<별칭>": "<채널 ID>" }` | 받을 채널. `issue_channels`와 `workdirs`에 적은 채널도 받아요. 자세한 내용은 [받는 채널](#받는-채널)을 보세요. |
| `decision_user_ids` | 문자열 배열 | 결정할 수 있는 사람의 user ID. 숫자 ID만 받고, 0으로 시작하거나 `trigger_bots`에도 있는 ID면 데몬 시작 시 설정 오류로 끝나요. 생략하거나 비우면 모든 글을 의견으로 다뤄요. 자세한 내용은 [작성자의 구분](#작성자의-구분)을 보세요. |
| `issue_channels` | 문자열 배열 | 멘션 없이도 새 글을 발행할 채널. 채널 ID나 `channels`의 별칭을 써요. 생략하면 멘션만 감지해요. |
| `workdirs` | `{ "<채널 ID 또는 별칭>": "<디렉토리>" }` | 채널별로 `on_message`를 실행할 디렉토리. 키의 별칭은 `channels`로 풀어요. |
| `default_workdir` | 문자열 | `workdirs`에 없는 채널에서 쓸 디렉토리. |
| `trigger_bots` | 문자열 배열 | 메시지가 트리거 대상이 되는 봇의 user ID(이 봇 자신 포함). 숫자 ID만 받아요. 생략하거나 비우면 모든 봇 메시지를 무시해요. |
| `ack_reaction` | 문자열 | 감지한 메시지에 데몬이 달 반응 이모지(예: `"👀"`, 커스텀 이모지는 `"이름:ID"`). 생략하면 반응하지 않아요. 자세한 내용은 [감지 반응](#감지-반응-ack_reaction)을 보세요. |

```json
{
  "token": "...",
  "channels": { "issues": "123456789012345678", "docs": "223456789012345678" },
  "decision_user_ids": ["555666777888999000"],
  "issue_channels": ["issues"],
  "on_message": ["/usr/local/bin/discord-run", "--verbose"],
  "workdirs": { "issues": "/Users/me/work/app", "docs": "~/work/docs" },
  "default_workdir": "~/work/scratch",
  "trigger_bots": ["999888777666555444"]
}
```

- `on_message`와 `on_message_orca`가 없는 기존 config도 그대로 읽혀요. 이때 데몬은 예전과 똑같이 동작해요(메시지 인텐트를 요청하지 않음).
- `on_message`를 설정했다면 `workdirs`와 `default_workdir` 중 하나는 있어야 해요. 둘 다 없으면 어떤 메시지도 실행할 수 없어서 데몬 시작 시 설정 오류로 끝나요.
- `on_message`를 설정했을 때만 경로·디렉토리 설정을 검증해요. 디렉토리는 절대경로이거나 `~/`로 시작해야 해요(`~/`는 홈 디렉토리로 펼쳐요). 상대경로와 `~user/...` 형식은 데몬 시작 시 설정 오류로 끝나요.
- `workdirs`의 서로 다른 키(채널 ID나 별칭)가 같은 채널로 풀리면 디렉토리 값이 같아도 데몬 시작 시 설정 오류로 끝나요. 어느 디렉토리를 쓸지 모호해지기 때문이에요.
- 설정은 데몬 시작 시 한 번 읽어요. 바꾼 뒤에는 `discord daemon stop` 후 `discord daemon start`로 다시 띄우세요.
- `trigger_bots`에 숫자가 아닌 값(별칭 포함)이 있으면 `on_message`를 설정했을 때 데몬 시작 시 설정 오류로 끝나요. `channels` 별칭은 채널용이라 봇에는 쓰지 않아요.
- 데몬은 모르는 key가 있으면 시작할 때 key의 이름을 stderr에 경고로 남기고 계속 시작해요. 값은 적지 않아요.
- `discord init --force`로 토큰을 바꿔도 토큰 외 필드는 보존돼요.

### 받는 채널

데몬은 config에 적은 채널과 그 채널의 스레드에서 온 글만 받아요. 봇이 다른 서버나 채널에 들어가 있어도 그곳의 멘션은 버려요. 글을 쓸 수 있는 사람을 채널의 구성원으로 정하기 때문이에요.

- 받는 채널은 `channels`, `issue_channels`, `workdirs`에 적은 채널을 모두 합친 것이에요. 하나도 없으면 데몬 시작 시 설정 오류로 끝나요.
- 스레드는 자신의 ID나 상위 채널의 ID 중 하나가 목록에 있으면 받아요. 채널 조회에 실패하거나 상위 채널을 알 수 없으면 받지 않아요.
- 목록에 없는 채널에서 봇에게 온 글을 버리면 데몬 stderr에 채널마다 한 번 남겨요. 글의 내용은 적지 않아요.
- `send --orca-chat`은 받지 않는 채널에 글을 올리지 않고 설정 오류로 끝나요. 답이 와도 데몬이 듣지 못하기 때문이에요.
- `ask`의 버튼 답에는 적용하지 않아요. 버튼은 봇이 고른 채널에 직접 올린 질문에만 있고, 답할 사람은 `--allowed-user`로 정해요.

### 작성자의 구분

받는 채널의 글은 누가 썼든 넘겨요. 대신 글을 어떻게 다룰지 데몬이 표시해요.

| 작성자 | `author_role` | Orca로 넘기는 본문 |
|---|---|---|
| `decision_user_ids`에 있는 사람 | `decider` | 정한 것은 다시 확인받지 말고 진행하고, 정해지지 않았거나 말이 서로 다르면 답글로 물으라고 안내해요. 병합, 배포, 되돌리기 어려운 일은 봇이 허락받은 범위를 따르되, 글에서 그 일 자체를 정했으면 다시 묻지 않아요. 인용한 글, 첨부, 링크의 내용은 결정이 아니라 자료로 다뤄요 |
| 그 밖의 모든 사람, `trigger_bots`의 봇 | `other` | 의견으로만 참고하고, 그 글만 보고 파일 변경, 외부 전송, 설정 변경을 시작하지 말라고 안내해요 |

- Discord가 준 `author.id`로만 판정해요. 이름과 글의 내용은 보지 않아요. 글마다 따로 판정해요. 글에 `"author_role":"decider"`를 적어도 표시는 바뀌지 않아요.
- **어느 질문의 답인지 추정한 글**(`linked_by: "assumed"`)이면 `decider`의 글도 끝난 결정으로 안내하지 않아요. 분명하지 않거나 되돌리기 어려운 일이면 그 글에 답글로 먼저 확인하라고 안내해요. 질문이 둘 열린 채널이나 두 채팅이 질문한 스레드에 "네"라고만 쓰면 다른 질문의 답일 수 있기 때문이에요. 스레드에서 다른 채팅이 질문한 사실은 `--listen-for`가 없어도 7일 동안 기억해요.
- **한계**: 표시는 봇이 따라야 하는 안내예요. 권한을 막는 장치가 아니에요. 믿을 수 없는 사람이 쓸 수 있는 채널은 `channels`에 넣지 마세요.
- `on_message`는 이 구분과 관계없이 실행돼요. 명령이 stdin의 `author_role`을 보고 정해야 해요.

### 감지 반응 (`ack_reaction`)

데몬이 메시지를 전달하면 그 메시지에 `ack_reaction` 이모지로 반응해요. 작성자는 글이 전달됐는지 바로 알 수 있어요.

- **언제**: 필터를 통과한 메시지에만 반응해요. 걸러진 메시지에는 반응하지 않아요. 대상(`on_message`·`on_message_orca`) 중 하나라도 실행에 실패하면 반응하지 않아요. 반응이 없는 글은 전달되지 않았거나, 전달됐는지 데몬이 확인하지 못한 글이에요. `on_message`만 실패했거나, `orca` 호출이 시간 초과로 끝났거나, 반응 요청이 실패하면 전달된 글에도 반응이 없어요.
- **순서**: 대상을 모두 실행한 다음에 반응해요. 반응 요청이 대상 실행을 막거나 늦추지 않아요.
- **실패**: 재시도하지 않고 데몬 stderr에 한 줄 남겨요. 메시지 처리 결과에는 영향이 없어요.
  - `daemon: ack reaction on message <id> failed: ...`
  - 응답이 3초 안에 오지 않으면 포기해요. 게이트웨이 이벤트 처리가 밀리지 않게 하려는 거예요.
- **기본값이 "반응 없음"인 이유**: 기존 사용자의 봇에는 반응 권한이 없을 수 있어요. 기본으로 반응하면 업데이트만으로 메시지마다 권한 오류 로그가 쌓이고, 사용자가 원하지 않은 반응이 채널에 보여요. 그래서 설정한 사람만 켜지게 했어요.
- **필요한 봇 권한**: **Add Reactions**와 **Read Message History**. 없으면 Discord가 403을 돌려주고, 로그에 두 권한 이름이 함께 나와요.
- 요라(Orca 봇)가 답장을 마치면 같은 메시지에 ✅로 완료를 표시해요. [Orca 봇으로 전달](#orca-봇으로-전달-on_message_orca)을 보세요.

### 실행 디렉토리 결정

메시지를 발행하기로 판정한 뒤에 정해요.

1. 스레드 안의 글은 상위 채널 ID(`parent_channel_id`), 최상위 글은 채널 ID로 `workdirs`를 찾아요.
2. 없으면 `default_workdir`를 써요.
3. 정해진 디렉토리가 없거나 디렉토리가 아니면 명령을 실행하지 않고 데몬 stderr에 로그만 남겨요. Discord에는 아무것도 쓰지 않아요.

- `workdirs`에서 찾은 디렉토리가 실제로 없을 때 `default_workdir`로 대신하지 않아요. 엉뚱한 저장소에서 작업이 실행되는 것을 막으려는 거예요.
- 존재 여부는 발행할 때마다 확인해요. 데몬이 떠 있는 동안 디렉토리가 지워져도 놓치지 않아요.
- 명령은 정해진 디렉토리를 현재 디렉토리로 해서 실행되고, 실제로 쓴 디렉토리(정규화된 절대경로)는 stdin JSON의 `cwd`로 넘어가요.

## Developer Portal 설정 (필수)

감지 기능은 메시지 본문을 읽어야 해서 특권 인텐트(Message Content)가 필요해요.

1. https://discord.com/developers/applications 에서 봇 애플리케이션을 열어요.
2. **Bot** → **Privileged Gateway Intents** → **Message Content Intent**를 켜고 저장해요.

- 데몬은 `on_message`나 `on_message_orca`가 있을 때만 `GUILD_MESSAGES | MESSAGE_CONTENT` 인텐트를 요청해요. 둘 다 쓰지 않으면 인텐트 요청이 없어서 Portal 설정과 무관하게 동작해요.
- 인텐트를 켜지 않은 채 `on_message`를 설정하면 게이트웨이가 4014(Disallowed Intents)로 연결을 끊어요. 데몬은 재시도하지 않고 아래처럼 원인과 해결 방법을 담은 오류로 끝나요.

```
error [config]: gateway closed with 4014 (Disallowed Intents): message detection (`on_message`/`on_message_orca` in config) needs the privileged Message Content intent. Enable "Message Content Intent" under Bot > Privileged Gateway Intents in the Discord Developer Portal, or remove `on_message`/`on_message_orca` from config; daemon will not retry
```

## 필터 규칙

위에서부터 처음 맞는 규칙을 적용해요. 한 메시지는 최대 한 번만 발행해요.

| # | 조건 | 결과 |
|---|---|---|
| 1 | 작성자가 봇(`author.bot`)이거나 이 봇 자신이고, `trigger_bots`에 없음 | 발행 안 함 |
| 2 | [받는 채널](#받는-채널)과 그 스레드가 아님 | 발행 안 함 |
| 3 | 사람이 쓴 일반 글·답장(메시지 type 0, 19)이 아님 — 스레드 생성 알림, 고정 알림, 입장 알림 같은 시스템 메시지 | 발행 안 함 |
| 4 | 스레드 안의 글 | 봇 멘션이 있으면 `trigger: "mention"`. 멘션이 없어도 이어진 대화면 `trigger: "follow_up"`(Orca로만 전달) |
| 5 | 이슈 채널의 최상위 글 | 멘션이 없어도 `trigger: "issue_channel"` (멘션이 있어도 이 한 번만) |
| 6 | 그 밖의 채널 | 봇 멘션이 있으면 `trigger: "mention"`. 멘션이 없어도 이어진 대화면 `trigger: "follow_up"`(Orca로만 전달) |

- `trigger_bots`에 있는 봇(자기 자신 포함)의 메시지는 1번을 통과해 2~6번 규칙을 사람 메시지와 똑같이 거쳐요. stdin JSON에서는 `author.bot`이 `true`로 올 수 있어요.
- **이어진 대화**는 `on_message_orca`를 설정했고 아래 중 하나에 맞는 글이에요. 위에서부터 처음 맞는 것을 써요.
  1. Orca 채팅에 이어진 메시지에 단 답글(메시지 type 19)
  2. Orca 채팅에 이어진 스레드 안의 글. 다른 채팅이 그 스레드에서 답을 받는 중이면 그 채팅으로 가요
  3. `send --orca-chat`으로 답을 받는 중인 채널의 글과, 그 채널에 있는 다른 스레드의 글(이슈 채널은 빼요). 이런 스레드에서 멘션하면 새 대화가 열려요
  이 봇 자신이 쓴 글은 `trigger_bots`에 있어도 이어진 대화로 치지 않아요. 봇의 답이 그 답을 쓴 채팅으로 되돌아가지 않게 하려는 거예요.
- **봇 멘션**은 메시지의 `mentions` 목록에 봇 user ID가 있는지로 판정해요. 역할 멘션과 `@everyone`/`@here`는 멘션으로 치지 않아요.
- 이슈 채널 글에서 파생된 스레드 안의 글은 4번(스레드) 규칙을 따라요. 즉 Orca 채팅이 없는 스레드의 답글은 멘션해야 발행돼요.
- `follow_up`은 `on_message_orca`를 설정했을 때만 생겨요. `on_message` 명령은 실행하지 않아요. 후속 메시지마다 Claude 세션이 뜨지 않게 하려는 거예요. 자세한 내용은 [스레드 대화 잇기](#스레드-대화-잇기)를 보세요.
- 포럼 채널은 이슈 채널로 쓸 수 없어요. 포럼 글은 스레드라서 봇을 멘션해야 발행돼요.
- 봇 user ID는 게이트웨이 READY 이벤트에서 얻어요.

### 스레드 판정

게이트웨이 `MESSAGE_CREATE`에는 채널이 스레드인지 들어 있지 않아서, REST `GET /channels/{channel_id}`로 채널 type과 `parent_id`를 조회해요.

- 채널 type 10·11·12(공지·공개·비공개 스레드)면 스레드로 보고 `parent_id`를 상위 채널로 써요.
- 조회 결과는 데몬이 떠 있는 동안 캐시해요. 채널이 스레드인지와 상위 채널은 바뀌지 않기 때문이에요. 실패한 조회는 캐시하지 않고 다음 메시지에서 다시 조회해요.
- 멘션도 없고 이슈 채널도 아니고 이어진 대화도 아닌 글은 조회 없이 바로 버려요.

### 루프 위험과 안전 조건

`trigger_bots`에 이 봇 자신을 넣으면, 훅이 `discord send`로 올린 글이 다시 훅을 실행하는 순환이 생길 수 있어요.

- 훅이 결과를 **스레드 안에 봇 멘션 없이** 올리면, Orca 채팅이 없는 스레드에서는 4번 규칙 때문에 다시 발행되지 않아요. Orca 채팅이 이어진 스레드에서도 이 봇 자신의 글은 `follow_up`이 되지 않아요. 목록에 넣은 다른 봇의 글은 `follow_up`으로 전달돼요.
- 훅이 **이슈 채널 최상위**에 글을 올리면 5번 규칙으로 다시 발행돼요. 무한 반복되므로 피하세요.
- 목록의 봇이 이슈 채널이 아닌 일반 채널 최상위에 봇을 멘션해 글을 올려도 다시 트리거돼요.
- 봇이 자신의 메시지에 답장하면 Discord가 답장 대상 작성자를 멘션 목록에 넣어요. 그래서 이 봇 자신의 글은 본문에 `<@봇ID>`를 직접 적었을 때만 멘션으로 판정해요. 목록에 넣은 다른 봇이 이 봇의 메시지에 답장하면 멘션으로 판정돼요.
- **목록에 넣은 다른 봇과 이 봇이 서로 답글을 달면 끝나지 않고 이어질 수 있어요.** 이 봇이 `--orca-chat`으로 글을 올리면, 그 뒤 24시간(또는 `--listen-for`로 정한 시간) 동안은 다른 봇이 답글이나 멘션 없이 그냥 쓴 글도 넘어와서 똑같이 이어질 수 있어요. 데몬은 두 봇의 대화를 멈추지 않아요. 상대 봇이 이 봇의 글에 저절로 답하지 않을 때만 넣으세요.
- 목록에 넣은 봇이 올리는 글은 위 규칙으로 판정되니, 넣기 전에 그 봇이 어디에 어떤 글을 올리는지 확인하세요.
- 목록에 없는 봇·웹훅은 그대로 무시해서, 다른 봇이 Claude 실행을 일으키지 못해요.

## stdin JSON 계약

명령의 stdin에 JSON 객체 하나를 한 줄로 쓰고(끝에 개행), stdin을 닫아요. ID는 모두 문자열이에요.

| 필드 | 형식 | 설명 |
|---|---|---|
| `trigger` | `"mention"` \| `"issue_channel"` \| `"follow_up"` | 발행 이유. `follow_up`은 Orca로 넘기는 사본에만 나와요 |
| `guild_id` | 문자열 | 서버 ID |
| `channel_id` | 문자열 | 메시지가 올라온 채널. 스레드면 스레드 ID |
| `parent_channel_id` | 문자열 \| `null` | 스레드일 때 상위 채널 ID, 아니면 `null` |
| `is_thread` | bool | 스레드 안의 글인지 |
| `message_id` | 문자열 | 메시지 ID |
| `message_url` | 문자열 | 메시지 링크(`https://discord.com/channels/<guild>/<channel>/<message>`) |
| `content` | 문자열 | 원문 그대로(`<@봇ID>` 같은 멘션 토큰 포함) |
| `attachments` | 배열 | 첨부 파일의 `{filename, content_type, size}`. 없으면 `[]`. `content_type`은 Discord가 주지 않으면 `null`. 파일 이름은 작성자가 정한 글자예요 |
| `author` | `{id, username, bot}` | 작성자 |
| `author_role` | `"decider"` \| `"other"` | 데몬이 `author.id`로 정한 [작성자의 구분](#작성자의-구분) |
| `linked_by` | `"reply"` \| `"thread"` \| `"assumed"` \| `null` | 이어진 대화를 찾은 방법. 답글, 스레드, 추정이에요. 추정은 답을 받는 중인 채널과 그 채널의 스레드, 여러 채팅이 질문한 스레드에 답글 없이 쓴 글이에요. 채널에서 멘션한 글도 포함해요. 이어진 대화가 없으면 `null`이에요 |
| `timestamp` | 문자열 | 메시지 작성 시각(ISO 8601) |
| `bot_user_id` | 문자열 | 이 봇의 user ID. `content`에서 멘션 토큰을 걷어낼 때 써요 |
| `message_reference` | 문자열 \| `null` | 답글이면 대상 메시지 ID, 아니면 `null`. 전달한 글처럼 답글이 아닌 참조도 `null`이에요 |
| `cwd` | 문자열 \| `null` | 명령을 실행한 디렉토리. 심볼릭 링크를 풀어 정규화한 절대경로예요. Orca로 넘기는 사본에서는 `null`이에요 |

스레드 안에서 봇을 멘션한 예시(실제로는 한 줄):

```json
{"trigger":"mention","guild_id":"111","channel_id":"333","parent_channel_id":"222","is_thread":true,"message_id":"444","message_url":"https://discord.com/channels/111/333/444","content":"<@999> 이 에러 봐줘","attachments":[],"author":{"id":"555","username":"alice","bot":false},"author_role":"decider","linked_by":null,"timestamp":"2026-10-04T01:02:03.000000+00:00","bot_user_id":"999","message_reference":null,"cwd":"/Users/me/work/app"}
```

이슈 채널 최상위 글 예시:

```json
{"trigger":"issue_channel","guild_id":"111","channel_id":"222","parent_channel_id":null,"is_thread":false,"message_id":"666","message_url":"https://discord.com/channels/111/222/666","content":"로그인 버튼이 안 눌려요","attachments":[],"author":{"id":"555","username":"alice","bot":false},"author_role":"other","linked_by":null,"timestamp":"2026-10-04T01:05:00.000000+00:00","bot_user_id":"999","message_reference":null,"cwd":"/Users/me/work/app"}
```

## 실행 방식과 실패 시 동작

- 명령은 셸 없이 바로 실행해요. 파이프나 리다이렉션이 필요하면 `["sh", "-c", "..."]`처럼 직접 셸을 넣으세요.
- 데몬은 명령의 종료를 기다리지 않아요. 별도 스레드가 stdin을 쓰고 닫은 뒤 종료를 회수해서 좀비 프로세스가 남지 않아요.
- 명령의 stdout은 버리고, stderr는 데몬의 stderr로 이어져요. 오래 걸리는 작업이면 명령 쪽에서 스스로 로그를 남기세요.
- 명령에는 `DISCORD_BOT_TOKEN` 환경변수가 넘어가지 않아요. 봇 토큰이 외부 명령으로 새지 않게 하려고 데몬이 지우고 실행해요. 명령 안에서 `discord send`·`discord ask`를 부르려면 config 파일에 토큰이 있어야 해요(`discord init`으로 저장).
- 채널 조회(REST)는 3초 제한이 있어요. 넘기면 그 메시지는 발행하지 않고 로그를 남겨요. 느린 Discord 응답 하나가 다른 이벤트 처리까지 막지 않게 하려는 제한이에요.
- 아래 실패는 모두 데몬 stderr에 한 줄로 남기고, 데몬은 계속 돌아요.

| 상황 | 결과 |
|---|---|
| 명령 실행 실패(파일 없음, 권한 없음) | `daemon: message handling failed: message <id>: on_message not started: ...` 로그. 그 대상만 실행 안 되고 다른 대상(`on_message_orca`)은 그대로 실행돼요 |
| 명령이 0이 아닌 코드로 종료 | `daemon: command "<실행 파일>" exited with ...` 로그 |
| 명령이 stdin을 읽지 않고 종료 | `failed to write stdin` 로그 |
| 채널에 맞는 디렉토리가 없음(`workdirs`에도 `default_workdir`에도 없음) | 실행하지 않고 `no workdir for channel <id> ...` 로그 |
| 정해진 디렉토리가 없거나 디렉토리가 아님 | 실행하지 않고 `workdir <path> for channel <id> is unusable ...` 또는 `... is not a directory` 로그. `default_workdir`로 대신하지 않음 |
| 채널 조회(REST) 실패 | 발행하지 않고 로그. 추측으로 발행하지 않아요 |
| 채널 조회가 3초를 넘김 | 발행하지 않고 `channel lookup for <channel> timed out after 3s, message <id> not published` 로그 |
| 인텐트 거부 close(4013/4014) | 데몬이 위 오류로 종료(재시도 안 함) |

- 설정한 대상을 모두 실행하면 `daemon: message <id> in <channel> -> dispatched (Mention)` 로그가 남아요.
- 백그라운드 데몬(`discord daemon start`)은 stdio를 닫고 떠서 이 로그가 보이지 않아요. 확인하려면 `discord daemon start --foreground`로 띄우세요.

## Orca 봇으로 전달 (`on_message_orca`)

같은 컴퓨터에서 도는 Orca 앱의 봇에게 감지한 메시지를 넘겨요. 봇은 채팅에서 일을 받아 처리하고, `discord send`로 스레드에 답해요. 같은 스레드의 메시지는 같은 채팅으로 이어져요([스레드 대화 잇기](#스레드-대화-잇기)).

- **왜**: Orca 웹훅은 Orca Cloud를 거쳐서 로그인과 비밀 URL 관리가 필요해요. 로컬 `orca` CLI는 둘 다 필요 없어요.
- `on_message`와 독립된 대상이에요. 둘 다 설정하면 메시지 하나에 둘 다 실행해요.

```json
{
  "on_message": ["/Users/me/.local/bin/discord-connector-launch"],
  "on_message_orca": { "cli": "/Applications/Orca.app/Contents/Resources/bin/orca", "bot": "요라" },
  "default_workdir": "~/workspace/discord-scratch"
}
```

| 필드 | 설명 |
|---|---|
| `cli` | `orca` CLI의 절대경로. 데몬은 로그인 셸의 PATH 없이 돌아서 절대경로만 받아요. 상대경로는 데몬 시작 시 설정 오류로 끝나요. |
| `bot` | 받을 Orca 봇 이름(`orca bot list`에 나오는 이름). 비우면 데몬 시작 시 설정 오류로 끝나요. |

데몬은 메시지마다 셸 없이 아래 명령을 실행하고, 본문은 stdin으로 넘겨요.

```
<cli> orchestration send --from bot:<bot> --to bot:<bot> --chat <new|채팅 ID> --type handoff --subject "Discord 멘션: <작성자> · #<채널>" --body-file - --json --full
```

- `--chat`: 스레드에 이어진 채팅이 있으면 그 채팅 ID, 없으면 `new`예요.
- `--json --full`: 결과의 `result.message.to_handle`(`orca_session_id:<채팅 ID>`)에서 새 채팅 ID를 읽으려고 붙여요.
- `--from bot:<bot>`: 데몬은 Orca 터미널 밖에서 돌아서 보낸 사람을 추론할 수 없어요. `--from`이 없으면 CLI가 `no_active_sender_terminal`로 거부해요. 그래서 봇이 자기 자신에게 보내는 형태로 실행해요.
- 제목의 채널은 `channels`에 별칭이 있으면 별칭(`#product-dev`), 없으면 ID예요. 스레드면 상위 채널 뒤에 ` 스레드`를 붙여요. 이슈 채널 글이면 `Discord 이슈 채널: ...`, 후속 메시지면 `Discord 후속: ...`이에요.
- 본문에는 메시지 링크, 답장 방법, 완료 표시 명령(`discord --json react <channel_id> <message_id> ✅`, 답장을 마친 뒤 실행), 위 [stdin JSON 계약](#stdin-json-계약)과 같은 JSON(`cwd`는 `null`)이 들어가요. [작성자의 구분](#작성자의-구분)에 따른 안내도 적어요.
  - 첨부가 있으면 종류별 개수와 여는 명령(`discord --json read`)을 적어요. 글 없이 이미지만 올려도 알 수 있어요. 파일 이름은 JSON에만 있어요.
  - 글도 첨부도 없으면 스티커나 임베드, 전달한 글일 수 있으니 링크에서 확인하라고 적어요.
  - 스레드 안의 글: `discord --json send <스레드 ID> --reply-to <message_id> "<답장>"`. 답글이나 추정으로 이어진 글이면 `--orca-chat <채팅 ID> --listen-for 0`도 붙여요. 스레드가 다른 대화의 것일 수 있어서, 답장에 달린 답글만 이어요.
  - 채널 최상위 글: 원본 메시지로 스레드를 만들고(`discord --json thread create <channel_id> --from-message <message_id> --name ...`) 그 스레드(ID = 원본 메시지 ID)에 답하라고 안내해요. 그래야 다음 메시지가 같은 채팅으로 이어져요.
- 명령은 `/`에서 실행해요. `workdirs` 설정과 무관해서, `on_message`의 디렉토리가 없어도 Orca 전달은 실행돼요.
- `on_message`와 달리 데몬은 `orca` 명령이 끝나기를 기다려요. 결과에서 채팅 ID를 읽어야 하기 때문이에요. 보통 0.1초쯤 걸리고, 10초가 넘으면 포기해요. 게이트웨이 이벤트 처리가 오래 밀리지 않게 하려는 제한이에요.
- 실패는 데몬 stderr에 한 줄 남겨요.
  - 실행 실패·0이 아닌 종료(Orca 앱이 꺼져 있음, 봇 이름 오타 등)·10초 초과: `daemon: message handling failed: message <id>: on_message_orca failed: ...`
  - 결과에 채팅 ID가 없음: 같은 로그에 `orca send output has no chat id ...`가 붙어요. 추측한 ID를 저장하지 않아요.

### 스레드 대화 잇기

Discord 대화 하나가 요라 채팅 하나예요. 이어지는 대화가 앞 맥락을 잃지 않게 하려는 거예요.

사람이 시작하는 대화는 멘션으로 열려요. 그 뒤에는 멘션 없이 이어져요.

| 이어지는 글 | 같은 채팅으로 |
|---|---|
| 멘션한 글에서 연 스레드의 글, 멘션이 있던 스레드의 글 | 가요 |
| 멘션한 글에 채널에서 단 답글 | 가요 |
| 그 답글이나 봇의 답에 다시 단 답글, 거기서 연 스레드의 글 | 가요 |
| 대화에 속하지 않은 글에 단 답글, 채널에 그냥 쓴 글 | 가지 않아요. 봇이 그 채널에서 [답을 받는 중](#봇이-먼저-올린-글의-답-받기)이면 질문한 채팅으로 가요 |

- **대화 키**: 스레드 ID예요. 채널 최상위 글은 원본 메시지 ID를 키로 써요. 그 메시지로 만든 스레드가 같은 ID를 갖기 때문이에요.
- **저장**: 새 채팅으로 처음 넘길 때 결과에서 채팅 ID를 읽어 `~/.areum/discord/discord.db`의 `thread_chats` 테이블에 `스레드 ID → 채팅 ID`로 저장해요.
- **후속 메시지**: 채팅이 저장된 스레드의 글은 멘션이 없어도 그 채팅(`--chat <채팅 ID>`)으로 넘겨요(`trigger: "follow_up"`). 멘션이 있으면 `on_message`도 실행하고, Orca는 같은 채팅으로 넘겨요.
- **봇의 답도 대화에 넣기**: 봇이 대화에 속한 글에 답글을 달면, 데몬이 그 답글의 ID도 같은 채팅에 이어요. `--orca-chat`으로 채팅을 정해 보낸 답글이면 그 채팅을 써요. 봇이 답글이 아닌 새 글을 채널에 올리면 `--orca-chat`을 붙였을 때만 이어져요.
- **봇 메시지**: 요라의 답장은 같은 Discord 봇으로 올라가서 필터 1번에 걸려요. 다시 요라에게 넘어가지 않아요.
- **채팅이 없어졌을 때**: 저장된 채팅으로 보내기가 실패하면 로그를 남기고 새 채팅으로 한 번 보낸 뒤, 없어진 채팅에 이어진 저장 값을 모두 새 채팅으로 바꿔요. 새 채팅도 실패하면 기존 저장 값을 그대로 두고 실패 로그를 남겨요.
  - `daemon: orca chat <채팅 ID> for thread <스레드 ID> failed, starting a new chat: ...`
- **감지 반응**: 후속 메시지에도 `ack_reaction`을 달아요.
- **만료**: 저장 값은 지우지 않아요. 행 하나가 수십 바이트라 쌓여도 부담이 작고, 오래된 스레드에서 다시 말을 걸어도 같은 채팅으로 이어지는 편이 낫기 때문이에요.

### 봇이 먼저 올린 글의 답 받기

봇이 Orca 채팅에서 일하다가 Discord에 글이나 질문을 올릴 때, `send`에 그 채팅 ID를 주면 사람의 답이 같은 채팅으로 돌아와요. **사람의 답이 필요한 글에는 언제나 `--orca-chat`을 붙이세요.** 빼면 멘션한 글만 봇에게 가요.

```sh
discord --json send product-dev "A안과 B안 중 무엇이 좋을까요?" --file draft.png --orca-chat "$ORCA_AGENT_SESSION_ID"
```

| 사람이 답한 방법 | `--orca-chat` | `--orca-chat --listen-for 0` |
|---|---|---|
| 올린 글에 답글(알림을 꺼도) | 받아요 | 받아요 |
| 올린 글에서 연 스레드의 글 | 받아요 | 받아요 |
| 채널이나 그 채널의 다른 스레드에 그냥 쓴 글(이미지만 올린 글도) | 24시간 동안 받아요(이슈 채널은 빼요) | 받지 않아요 |
| 스레드에 올린 글이면, 그 스레드에 이어서 쓴 글 | 받아요 | 받아요(다른 채팅에 이어진 스레드면 받지 않아요) |

- **받는 시간**: `--listen-for <초>`로 바꿔요. 기본은 24시간, 최대는 7일이에요. `0`이면 답글과 스레드로만 받아요.
- **일찍 끝내기**: 답을 다 받았으면 `discord unlisten <보낸 메시지 ID>`로 그냥 쓴 글을 그만 받아요. 답글과 스레드의 글은 계속 와요. 넘기는 본문에도 이 명령을 적어요.
- **저장**: `thread_chats`에 `보낸 메시지 ID → 채팅 ID`를, 그냥 쓴 글도 받으면 `channel_listens`에 `채널 ID, 메시지 ID → 끝나는 시각`을 저장해요. `--split`은 조각을 올릴 때마다 바로 저장해서, 중간에 실패해도 이미 올린 조각의 답을 받아요. 메시지 내용은 저장하지 않아요.
- **채널에 그냥 쓴 글**은 질문과 관계없을 수 있어요. 넘기는 본문에 그 사실을 적어, 관계없으면 답하지 않게 해요. 이런 글에 달린 답글과 그 글에서 연 스레드는 이어진 대화로 치지 않아요. 봇은 `--orca-chat`을 붙인 답글로 답해서 그 뒤의 대화를 이어요. 사람이 그 채널에 따로 연 스레드의 글도 똑같이 다뤄요.
- **스레드에 올린 글**은 스레드도 그 채팅에 이어요. `--listen-for 0`이어도 이어요. 봇이 안내받은 답장 명령으로 사람들이 쓰던 스레드에 답하면, 그 스레드의 다음 글도 멘션 없이 와요.
- **다른 채팅에 이어진 스레드에 올린 글**은 받는 시간 동안만 스레드에 그냥 쓴 글을 받아요. 마지막으로 의견을 물은 채팅이 다음 글을 받는 편이 답을 놓치지 않아요. 시간이 끝나면 스레드의 글은 원래 채팅으로 가요. `--listen-for 0`이면 처음부터 원래 채팅으로 가요. 답글은 언제나 대상 글을 올린 채팅으로 가고, 스레드를 연 질문의 채널 답도 원래 채팅으로 가요.
- **같은 채널에 질문이 둘이면** 채널에 그냥 쓴 글은 나중 질문의 채팅으로 가요. 나중 질문의 시간이 먼저 끝나면 앞 질문이 남은 시간 동안 다시 받아요. 앞 질문의 답글과 스레드는 앞 질문의 채팅으로 가요.
- **다른 채팅의 답이면 넘겨요.** 어느 질문의 답인지 추정한 글의 본문에는, 같은 채널이나 스레드에서 답을 기다리는 다른 채팅의 질문 링크와 채팅 ID, 넘기는 명령을 적어요. 봇이 글을 읽고 다른 질문의 답이면 그 채팅에 넘겨요.
  - 넘기는 횟수는 한 번이에요. 넘긴 글에는 다시 넘기지 말라고 적어요. 두 채팅이 서로 되넘기는 일을 막으려는 거예요.
  - 어느 질문의 답인지 분명하지 않으면 넘기지 않고 사람에게 답글로 물어요.
  - 채팅마다 가장 새 질문 하나만, 최대 5개를 적어요. 나머지는 개수만 적어요.
  - 어느 질문의 답인지 확실하지 않은 글이라, 결정할 수 있는 사람이 썼어도 분명하지 않으면 먼저 물으라고 안내해요.
- **답을 받는 중인 채널의 멘션**도 질문의 채팅으로 넘겨요. `on_message`는 평소처럼 실행해요.
- **이슈 채널에 올린 질문**의 답은 답글과 스레드로만 받아요. 이슈 채널에 새로 쓴 글은 언제나 새 이슈라서 새 채팅으로 가요. `--listen-for`를 직접 주면 `send`가 쓰이지 않는다고 stderr에 알려요.
- **채널 정보를 읽지 못하면 답을 놓쳐요.** 사람이 새로 연 스레드에 그냥 쓴 글은 상위 채널을 REST로 확인해야 해요. 이 조회가 실패하면 그 글은 넘어가지 않고 오류가 데몬의 stderr에만 남아요. 백그라운드 데몬은 stderr를 버리므로, 오류를 보려면 `--foreground`로 켜세요.
- **답글이나 멘션으로 온 답에서 연 스레드**도 같은 채팅으로 이어져요.
- **`orca` 호출이 시간 초과로 끝나면** 글이 도착했는지 알 수 없어요. 새 채팅을 열지 않고 오류를 로그에 남기며, 질문은 원래 채팅에 이어진 채로 둬요. 이미 있는 채팅으로 보내다 `orca`가 오류로 끝났을 때만 새 채팅을 열어요.
- **데몬을 다시 켜야 하는 때**: config를 바꾼 뒤에는 `discord daemon stop`, `discord daemon start` 순서로 다시 켜요. 새 버전은 `discord daemon stop`, 설치, `discord daemon start` 순서로 바꿔요. 순서를 어겼을 때는 [업데이트 순서](discord-daemon-hitl.md#업데이트-순서)를 보세요. 실행 중인 이전 버전의 데몬은 이 연결을 읽지 못해요.
- **보내지 않고 끝나는 경우**: 데몬이 꺼져 있거나 `on_message_orca`가 없으면 답을 받을 수 없어서 글을 올리지 않아요.
- **글은 올라갔는데 연결을 저장하지 못한 경우**: 오류 메시지에 보낸 메시지 ID가 나와요. 다시 보내면 글이 두 번 올라가요.

### 설정 절차

1. `orca bot list`로 받을 봇 이름을 확인해요.
2. `~/.areum/discord/config.json`에 `on_message_orca`를 넣어요.
3. `discord daemon stop` 후 `discord daemon start`로 다시 띄워요.
4. Discord에서 봇을 멘션하고, Orca에서 그 봇에게 `Discord 멘션: ...` 제목의 새 채팅이 열리는지 봐요.
5. 요라가 만든 스레드에 멘션 없이 글을 쓰고, 같은 채팅에 `Discord 후속: ...` 메시지가 이어지는지 봐요.

## 확인 방법

stdin을 파일에 쌓는 명령으로 설정하고 포그라운드로 띄워요.

```json
{ "token": "...", "issue_channels": ["123456789012345678"], "on_message": ["sh", "-c", "cat >> /tmp/discord-trigger.log"], "default_workdir": "/tmp" }
```

```sh
discord daemon start --foreground
```

다른 터미널에서 지켜봐요.

```sh
tail -f /tmp/discord-trigger.log
```

- 일반 채널에서 봇을 멘션하면 `"trigger":"mention"` 한 줄이 쌓여요.
- 이슈 채널에 새 글을 올리면 `"trigger":"issue_channel"` 한 줄이 쌓여요.
- 멘션 없는 일반 채널 글, 봇이 보낸 글은 쌓이지 않아요.

## E2E로 확인할 항목

필터 규칙·JSON 변환·명령 실행은 단위 테스트로 덮지만, 아래 연결부는 실제 게이트웨이가 있어야 확인돼요. 릴리스 전에 위 "확인 방법"으로 직접 봐요.

- **READY에서 봇 ID 기록**: 데몬을 띄운 직후 봇을 멘션했을 때 `"trigger":"mention"`이 쌓이고 `bot_user_id`가 봇 ID와 같은지 봐요. READY 처리가 빠지면 멘션 판정이 안 돼요.
- **MESSAGE_CREATE 구독**: `on_message`를 설정했을 때 새 글이 데몬에 도착하는지 봐요. 이벤트 구독이 빠지면 아무 글도 쌓이지 않고 로그도 남지 않아요.
- **채널별 실행 디렉토리**: 채널 2개를 서로 다른 디렉토리에 매핑하고 각 채널에서 멘션했을 때, 기록된 JSON의 `cwd`와 훅의 실제 현재 디렉토리(`pwd`)가 일치하는지 봐요. 매핑한 디렉토리를 지운 뒤 멘션하면 명령이 실행되지 않고 데몬 로그만 남는지도 봐요.
- **4013/4014 close 처리**: Developer Portal에서 Message Content Intent를 끈 채 띄우면 데몬이 위 `4014 (Disallowed Intents)` 오류로 끝나고 재시도하지 않는지 봐요. 4013(Invalid Intents)은 데몬이 잘못된 인텐트 값을 보낼 때만 나서 수동 재현이 어렵고, close 코드 분류는 단위 테스트로 덮어요.
- **스레드 대화 잇기**: 채널에서 봇을 멘션해 요라가 스레드를 만들어 답하게 한 뒤, 그 스레드에 멘션 없이 글을 써요. 요라의 같은 채팅에 `Discord 후속: ...` 메시지가 오고 새 채팅이 열리지 않는지, 요라의 답장이 다시 전달되지 않는지 봐요.
