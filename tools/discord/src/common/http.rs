use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::common::api::{
    ANSWER_NONCE, ChannelActivity, ChannelInfo, CreateThreadRequest, CreatedThread, DiscordApi,
    FilePart, Message, SendRequest, SentMessage,
};
use crate::common::error::{AppError, ErrorKind};

pub(crate) const API_BASE: &str = "https://discord.com/api/v10";
const USER_AGENT: &str = "DiscordBot (https://github.com/kys0213/areum-lab-tools, 0.0.0)";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RATE_LIMIT_RETRIES: u32 = 3;

/// Live Discord REST client.
pub struct HttpDiscordApi {
    client: reqwest::Client,
    token: String,
    /// Fixed to Discord's REST base in production; kept as a field (not the
    /// `API_BASE` const directly) rather than baked into every call site.
    base_url: String,
    quotes_bodies: bool,
    /// The longest `Retry-After` a call waits out instead of failing with it.
    max_retry_sleep_ms: u64,
}

impl HttpDiscordApi {
    pub fn new(token: String) -> Self {
        Self::with_client(build_client(), token, API_BASE)
    }

    /// Reuses an existing connection pool. A long-running caller that acts
    /// for a different bot on every request (the MCP server) shares one
    /// [`reqwest::Client`] and only swaps the token.
    pub(crate) fn with_client(client: reqwest::Client, token: String, base_url: &str) -> Self {
        Self {
            client,
            token,
            base_url: base_url.to_owned(),
            quotes_bodies: true,
            max_retry_sleep_ms: MAX_RETRY_SLEEP_MS,
        }
    }

    /// For a caller whose errors go to a log file: a response body may hold
    /// what people wrote, and the URL of an interaction its token.
    pub(crate) fn without_bodies_in_errors(mut self) -> Self {
        self.quotes_bodies = false;
        self
    }

    /// For a caller that must not stand still: a longer `Retry-After` comes
    /// back in the error, for it to ask again when that time is over.
    pub(crate) fn waiting_at_most(mut self, limit: Duration) -> Self {
        self.max_retry_sleep_ms =
            u64::try_from(limit.as_millis()).expect("a wait in milliseconds fits");
        self
    }

    #[cfg(test)]
    pub(crate) fn longest_wait_ms(&self) -> u64 {
        self.max_retry_sleep_ms
    }

    #[cfg(test)]
    pub(crate) fn error_for_unreadable(&self, body: &[u8]) -> AppError {
        let err = serde_json::from_slice::<Message>(body).unwrap_err();
        self.deserialize_error(body, &err)
    }

    fn status_error(&self, status: u16, body: &str) -> AppError {
        let error = status_error(status, body);
        if self.quotes_bodies {
            return error;
        }
        let code = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|body| body.get("code")?.as_u64());
        AppError {
            message: match code {
                Some(code) => format!("Discord API returned {status} (code {code})"),
                None => format!("Discord API returned {status}"),
            },
            ..error
        }
    }

    fn network_error(&self, err: reqwest::Error) -> AppError {
        network_error(match self.quotes_bodies {
            true => err,
            false => err.without_url(),
        })
    }

    fn deserialize_error(&self, body: &[u8], err: &serde_json::Error) -> AppError {
        if self.quotes_bodies {
            return deserialize_error(body, err);
        }
        AppError::new(
            ErrorKind::Api,
            format!(
                "failed to deserialize Discord response at line {} column {}",
                err.line(),
                err.column()
            ),
        )
    }
}

/// The REST client configuration every Discord call uses.
pub(crate) fn build_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .expect("static timeout + user-agent config is always a valid client")
}

impl HttpDiscordApi {
    async fn threads(&self, url: String) -> Result<Vec<ChannelActivity>, AppError> {
        #[derive(serde::Deserialize)]
        struct Listed {
            threads: Vec<ChannelActivity>,
        }
        let listed: Listed = self.execute(self.authorized(self.client.get(url))).await?;
        Ok(listed.threads)
    }

    fn authorized(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.header("Authorization", format!("Bot {}", self.token))
    }

    /// Sends `request`, retrying on 429 up to [`MAX_RATE_LIMIT_RETRIES`] times,
    /// and returns the successful response for the caller to consume. Every
    /// non-2xx/429 outcome maps to a classified [`AppError`] — no
    /// fallback/default substitution on mismatch. Shared by [`Self::execute`]
    /// (parse a JSON body) and [`Self::execute_unit`] (discard the body).
    async fn send_retrying(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, AppError> {
        let mut retries = 0;
        loop {
            // Cloned per attempt: the same builder is resent on 429 retries.
            let attempt = request.try_clone().expect(
                "requests built here carry a small JSON/query body and are always cloneable",
            );
            let response = attempt.send().await.map_err(|e| self.network_error(e))?;
            let status = response.status();

            if status.is_success() {
                return Ok(response);
            }

            if status.as_u16() == 429 {
                let header = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let body_bytes = response.bytes().await.unwrap_or_default();
                let body_json: Option<serde_json::Value> = serde_json::from_slice(&body_bytes).ok();
                let retry_after_ms = parse_retry_after(header.as_deref(), body_json.as_ref());

                match retry_after_ms {
                    Some(ms)
                        if should_retry_after(ms, self.max_retry_sleep_ms)
                            && retries < MAX_RATE_LIMIT_RETRIES =>
                    {
                        retries += 1;
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        continue;
                    }
                    _ => return Err(rate_limit_error(retry_after_ms)),
                }
            }

            let body = response.text().await.unwrap_or_default();
            return Err(self.status_error(status.as_u16(), &body));
        }
    }

    /// Sends `request` and deserializes a 2xx body into `T`. A malformed body
    /// on success surfaces as an `Api` error rather than a default value.
    async fn execute<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, AppError> {
        let response = self.send_retrying(request).await?;
        let bytes = response.bytes().await.map_err(|e| self.network_error(e))?;
        serde_json::from_slice(&bytes).map_err(|err| self.deserialize_error(&bytes, &err))
    }

    /// Sends `request` and discards the success body. For endpoints whose 2xx
    /// response the caller does not read (interaction callback's 204, message
    /// edit's echoed object) — only the same success/error classification as
    /// [`Self::execute`] matters.
    async fn execute_unit(&self, request: reqwest::RequestBuilder) -> Result<(), AppError> {
        self.send_retrying(request).await.map(|_| ())
    }

    /// Same retry/classification semantics as [`Self::execute`], but rebuilds
    /// the request from `factory` on each attempt instead of `try_clone`-ing
    /// it. `reqwest`'s `try_clone()` returns `None` for a multipart body, so a
    /// multipart send cannot reuse [`Self::execute`]; the retry loop is
    /// duplicated here deliberately rather than refactoring the JSON path,
    /// whose behaviour is already verified.
    async fn execute_with_factory<T, F>(&self, factory: F) -> Result<T, AppError>
    where
        T: DeserializeOwned,
        F: Fn() -> reqwest::RequestBuilder,
    {
        let mut retries = 0;
        loop {
            let response = factory().send().await.map_err(|e| self.network_error(e))?;
            let status = response.status();

            if status.is_success() {
                let bytes = response.bytes().await.map_err(|e| self.network_error(e))?;
                return serde_json::from_slice(&bytes)
                    .map_err(|err| self.deserialize_error(&bytes, &err));
            }

            if status.as_u16() == 429 {
                let header = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let body_bytes = response.bytes().await.unwrap_or_default();
                let body_json: Option<serde_json::Value> = serde_json::from_slice(&body_bytes).ok();
                let retry_after_ms = parse_retry_after(header.as_deref(), body_json.as_ref());

                match retry_after_ms {
                    Some(ms)
                        if should_retry_after(ms, self.max_retry_sleep_ms)
                            && retries < MAX_RATE_LIMIT_RETRIES =>
                    {
                        retries += 1;
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        continue;
                    }
                    _ => return Err(rate_limit_error(retry_after_ms)),
                }
            }

            let body = response.text().await.unwrap_or_default();
            return Err(self.status_error(status.as_u16(), &body));
        }
    }
}

impl DiscordApi for HttpDiscordApi {
    async fn send_message(&self, req: &SendRequest) -> Result<SentMessage, AppError> {
        let url = format!("{}/channels/{}/messages", self.base_url, req.channel_id);
        // No files: a plain JSON body is cloneable, so use the verified
        // try_clone-based retry path. With files, the body is multipart (not
        // cloneable) and must be rebuilt per attempt via a factory.
        if req.files.is_empty() {
            let request = self
                .authorized(self.client.post(url))
                .json(&build_send_payload(req));
            self.execute(request).await
        } else {
            let payload_json = serde_json::to_string(&build_send_payload(req))
                .expect("send payload is plain data; serialization is infallible");
            let factory = || {
                let form = build_multipart_form(&payload_json, &req.files);
                self.authorized(self.client.post(url.as_str()))
                    .multipart(form)
            };
            self.execute_with_factory(factory).await
        }
    }

    async fn get_messages(
        &self,
        channel_id: &str,
        after: Option<&str>,
        limit: u8,
    ) -> Result<Vec<Message>, AppError> {
        let url = get_messages_url(&self.base_url, channel_id, after, limit);
        let request = self.authorized(self.client.get(url));
        self.execute(request).await
    }

    async fn create_thread(&self, req: &CreateThreadRequest) -> Result<CreatedThread, AppError> {
        let url = create_thread_url(&self.base_url, req);
        let request = self
            .authorized(self.client.post(url))
            .json(&build_create_thread_payload(req));
        self.execute(request).await
    }

    async fn create_interaction_response(
        &self,
        interaction_id: &str,
        token: &str,
        payload: &serde_json::Value,
    ) -> Result<(), AppError> {
        // Interaction callbacks authenticate by the interaction token in the
        // URL, not the bot token — but authorizing anyway is harmless and keeps
        // one request-building path.
        let url = interaction_callback_url(&self.base_url, interaction_id, token);
        let request = self.authorized(self.client.post(url)).json(payload);
        self.execute_unit(request).await
    }

    async fn edit_message_components(
        &self,
        channel_id: &str,
        message_id: &str,
        components: &serde_json::Value,
    ) -> Result<(), AppError> {
        let url = message_url(&self.base_url, channel_id, message_id);
        let request = self
            .authorized(self.client.patch(url))
            .json(&serde_json::json!({ "components": components }));
        self.execute_unit(request).await
    }

    async fn get_channel(&self, channel_id: &str) -> Result<ChannelInfo, AppError> {
        let url = get_channel_url(&self.base_url, channel_id);
        let request = self.authorized(self.client.get(url));
        self.execute(request).await
    }

    async fn get_message(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<serde_json::Value, AppError> {
        let url = message_url(&self.base_url, channel_id, message_id);
        let request = self.authorized(self.client.get(url));
        self.execute(request).await
    }

    async fn messages_after(
        &self,
        channel_id: &str,
        after: &str,
        limit: u8,
    ) -> Result<Vec<serde_json::Value>, AppError> {
        let url = get_messages_url(&self.base_url, channel_id, Some(after), limit);
        let request = self.authorized(self.client.get(url));
        self.execute(request).await
    }

    async fn channel_activity(&self, channel_id: &str) -> Result<ChannelActivity, AppError> {
        let url = get_channel_url(&self.base_url, channel_id);
        let request = self.authorized(self.client.get(url));
        self.execute(request).await
    }

    async fn active_threads(&self, guild_id: &str) -> Result<Vec<ChannelActivity>, AppError> {
        let url = format!("{}/guilds/{guild_id}/threads/active", self.base_url);
        self.threads(url).await
    }

    async fn archived_threads(&self, channel_id: &str) -> Result<Vec<ChannelActivity>, AppError> {
        let url = format!(
            "{}/threads/archived/public?limit=100",
            get_channel_url(&self.base_url, channel_id)
        );
        self.threads(url).await
    }

    async fn add_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), AppError> {
        let url = reaction_url(&self.base_url, channel_id, message_id, emoji);
        let request = self.authorized(self.client.put(url));
        self.execute_unit(request).await.map_err(reaction_error)
    }

    async fn remove_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), AppError> {
        let url = reaction_url(&self.base_url, channel_id, message_id, emoji);
        let request = self.authorized(self.client.delete(url));
        self.execute_unit(request).await.map_err(reaction_error)
    }
}

/// The emoji goes in as one percent-encoded path segment, so a stray `/` or
/// `?` in user input cannot change which endpoint is called. `:` stays as-is,
/// which is the `name:id` form Discord expects for a custom emoji.
fn reaction_url(base_url: &str, channel_id: &str, message_id: &str, emoji: &str) -> String {
    let mut url = reqwest::Url::parse(base_url).expect("API base url is a valid absolute url");
    url.path_segments_mut()
        .expect("an http(s) url always has path segments")
        .extend([
            "channels",
            channel_id,
            "messages",
            message_id,
            "reactions",
            emoji,
            "@me",
        ]);
    url.into()
}

/// A bare 403 on a reaction says only "Missing Permissions"/"Missing Access";
/// name the two permissions a reaction needs so the operator knows the fix.
fn reaction_error(err: AppError) -> AppError {
    if err.http_status != Some(403) {
        return err;
    }
    AppError {
        message: format!(
            "{} — the bot needs Add Reactions and Read Message History permissions in this channel",
            err.message
        ),
        ..err
    }
}

fn get_channel_url(base_url: &str, channel_id: &str) -> String {
    format!("{base_url}/channels/{channel_id}")
}

fn interaction_callback_url(base_url: &str, interaction_id: &str, token: &str) -> String {
    format!("{base_url}/interactions/{interaction_id}/{token}/callback")
}

fn message_url(base_url: &str, channel_id: &str, message_id: &str) -> String {
    format!("{base_url}/channels/{channel_id}/messages/{message_id}")
}

/// Pure JSON body assembly for `send_message`, testable without a network
/// round trip. `reply_to: None` omits the `message_reference` key entirely
/// rather than sending it as `null` — Discord's own default for a present
/// `message_reference` is `fail_if_not_exists=true`, so replying to a
/// deleted message surfaces as a plain 400 (`classify_status` -> `Api`).
///
/// When files are present this doubles as the multipart `payload_json` part
/// and gains an `attachments` descriptor array (`[{"id":0,"filename":...}]`)
/// binding each `files[N]` part to a name; the key is omitted with no files.
fn build_send_payload(req: &SendRequest) -> serde_json::Value {
    let mut payload = serde_json::json!({ "content": req.content });
    if let Some(message_id) = &req.reply_to {
        payload["message_reference"] = serde_json::json!({ "message_id": message_id });
    }
    if req.is_answer {
        payload["nonce"] = ANSWER_NONCE.into();
    }
    if !req.files.is_empty() {
        let descriptors: Vec<serde_json::Value> = req
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| serde_json::json!({ "id": index, "filename": file.filename }))
            .collect();
        payload["attachments"] = serde_json::Value::Array(descriptors);
    }
    payload
}

/// Builds the multipart body: a `payload_json` text part plus one `files[N]`
/// part per attachment. Rebuilt on every retry — `bytes.clone()` bumps an
/// `Arc` refcount rather than copying the buffer, so this stays cheap.
fn build_multipart_form(payload_json: &str, files: &[FilePart]) -> reqwest::multipart::Form {
    let mut form = reqwest::multipart::Form::new().text("payload_json", payload_json.to_owned());
    for (index, file) in files.iter().enumerate() {
        let part = reqwest::multipart::Part::stream(reqwest::Body::from(file.bytes.clone()))
            .file_name(file.filename.clone())
            .mime_str(&file.content_type)
            .expect("content_type comes from mime_guess and is always a valid MIME string");
        form = form.part(format!("files[{index}]"), part);
    }
    form
}

/// Pure URL+query assembly so the `after` Some/None branching is testable
/// without a network round trip. Ordering of returned messages is whatever
/// Discord sends back — sorting is the caller's responsibility.
fn get_messages_url(base_url: &str, channel_id: &str, after: Option<&str>, limit: u8) -> String {
    let mut url = format!("{base_url}/channels/{channel_id}/messages?limit={limit}");
    if let Some(after) = after {
        url.push_str("&after=");
        url.push_str(after);
    }
    url
}

/// Picks the message-derived vs. channel thread endpoint based on
/// `from_message_id`.
fn create_thread_url(base_url: &str, req: &CreateThreadRequest) -> String {
    match &req.from_message_id {
        Some(message_id) => format!(
            "{base_url}/channels/{}/messages/{message_id}/threads",
            req.channel_id
        ),
        None => format!("{base_url}/channels/{}/threads", req.channel_id),
    }
}

/// Body for either thread-creation endpoint: just `name`, the only field
/// Discord requires — no optional archive-duration/type fields.
fn build_create_thread_payload(req: &CreateThreadRequest) -> serde_json::Value {
    serde_json::json!({ "name": req.name })
}

/// Maps an HTTP status (already known not to be 2xx/429) to an [`ErrorKind`].
fn classify_status(status: u16) -> ErrorKind {
    match status {
        401 | 403 => ErrorKind::Auth,
        _ => ErrorKind::Api,
    }
}

fn status_error(status: u16, body: &str) -> AppError {
    let snippet: String = body.chars().take(200).collect();
    AppError {
        kind: classify_status(status),
        message: format!("Discord API returned {status}: {snippet}"),
        http_status: Some(status),
        retry_after_ms: None,
    }
}

fn rate_limit_error(retry_after_ms: Option<u64>) -> AppError {
    AppError {
        kind: ErrorKind::RateLimit,
        message: "Discord rate limit retries exhausted".to_string(),
        http_status: Some(429),
        retry_after_ms,
    }
}

fn network_error(err: reqwest::Error) -> AppError {
    AppError::new(
        ErrorKind::Network,
        format!("request to Discord failed: {err}"),
    )
}

fn deserialize_error(body: &[u8], err: &serde_json::Error) -> AppError {
    let snippet: String = String::from_utf8_lossy(body).chars().take(200).collect();
    AppError::new(
        ErrorKind::Api,
        format!("failed to deserialize Discord response: {err}; body: {snippet}"),
    )
}

/// Retry-after waits above this are not worth blocking the CLI process for —
/// `execute` returns `RateLimit` immediately instead of sleeping, so the
/// caller (agent) decides its own backoff for multi-minute delays.
const MAX_RETRY_SLEEP_MS: u64 = 300_000;

/// Whether `execute` should sleep and retry for a parsed retry-after value,
/// rather than returning `RateLimit` immediately. Pure so the boundary is
/// testable without driving a real 429 loop.
fn should_retry_after(retry_after_ms: u64, max_sleep_ms: u64) -> bool {
    retry_after_ms <= max_sleep_ms
}

/// Parses the 429 retry delay: `Retry-After` header (seconds, decimal) takes
/// priority over the JSON body's `retry_after` (seconds, float). `None` when
/// neither is parseable, including a value that parses as a float but is
/// negative/NaN/infinite — such a source is treated as unparseable and the
/// next source is tried, same as a plain parse failure.
fn parse_retry_after(header: Option<&str>, body: Option<&serde_json::Value>) -> Option<u64> {
    if let Some(ms) = header
        .and_then(|h| h.parse::<f64>().ok())
        .and_then(seconds_to_ms)
    {
        return Some(ms);
    }
    if let Some(ms) = body
        .and_then(|v| v.get("retry_after"))
        .and_then(|v| v.as_f64())
        .and_then(seconds_to_ms)
    {
        return Some(ms);
    }
    None
}

/// Converts seconds to milliseconds, rejecting negative/NaN/infinite input.
/// Without this guard, a hostile "-5" saturates to 0ms (tight retry loop)
/// and `f64::INFINITY` saturates to `u64::MAX`ms on the `as u64` cast.
fn seconds_to_ms(seconds: f64) -> Option<u64> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some((seconds * 1000.0).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_status_maps_auth_statuses() {
        assert_eq!(classify_status(401), ErrorKind::Auth);
        assert_eq!(classify_status(403), ErrorKind::Auth);
    }

    #[test]
    fn classify_status_maps_other_statuses_to_api() {
        assert_eq!(classify_status(400), ErrorKind::Api);
        assert_eq!(classify_status(404), ErrorKind::Api);
        assert_eq!(classify_status(500), ErrorKind::Api);
    }

    #[test]
    fn status_error_preserves_http_status_for_api_kind() {
        let err = status_error(404, "not found");
        assert_eq!(err.kind, ErrorKind::Api);
        assert_eq!(err.http_status, Some(404));
    }

    #[test]
    fn status_error_preserves_http_status_for_auth_kind() {
        let err = status_error(401, "unauthorized");
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.http_status, Some(401));
    }

    #[test]
    fn status_error_maps_403_to_auth_kind_and_preserves_body() {
        // Acceptance criterion: insufficient permissions on thread creation
        // (Discord 403 "Missing Access"/"Missing Permissions") must classify
        // as Auth, not a generic Api error.
        let err = status_error(403, r#"{"message":"Missing Access","code":50001}"#);
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.http_status, Some(403));
        assert!(err.message.contains("Missing Access"));
    }

    /// The words the reply guidance tells a refused reply by.
    #[test]
    fn deleted_original_is_told_from_a_server_error() {
        let body = r#"{"code":"REPLIES_UNKNOWN_MESSAGE"}"#;
        for (status, is_refused) in [(400, true), (500, false), (503, false)] {
            let message = status_error(status, body).message;
            assert!(message.contains("UNKNOWN_MESSAGE"));
            assert_eq!(message.contains("returned 400"), is_refused, "{message}");
        }
    }

    #[test]
    fn status_error_preserves_thread_already_created_body_verbatim() {
        // The command-layer test (`api_error_propagates_as_is` in
        // commands::thread) only checks the error already carries this text;
        // this pins that `status_error` is where that text is captured
        // verbatim from the Discord response body, not summarized/dropped.
        let err = status_error(400, r#"{"message":"THREAD_ALREADY_CREATED","code":160004}"#);
        assert_eq!(err.kind, ErrorKind::Api);
        assert!(err.message.contains("THREAD_ALREADY_CREATED"));
    }

    #[test]
    fn parse_retry_after_reads_header_seconds() {
        assert_eq!(parse_retry_after(Some("1.5"), None), Some(1500));
    }

    #[test]
    fn parse_retry_after_reads_header_integer_seconds() {
        assert_eq!(parse_retry_after(Some("2"), None), Some(2000));
    }

    #[test]
    fn parse_retry_after_reads_body_seconds() {
        let body = serde_json::json!({ "retry_after": 0.25 });
        assert_eq!(parse_retry_after(None, Some(&body)), Some(250));
    }

    #[test]
    fn parse_retry_after_prefers_header_over_body() {
        let body = serde_json::json!({ "retry_after": 9.0 });
        assert_eq!(parse_retry_after(Some("1.5"), Some(&body)), Some(1500));
    }

    #[test]
    fn parse_retry_after_none_when_neither_parses() {
        let body = serde_json::json!({ "unrelated": "field" });
        assert_eq!(parse_retry_after(None, Some(&body)), None);
        assert_eq!(parse_retry_after(Some("not-a-number"), None), None);
        assert_eq!(parse_retry_after(None, None), None);
    }

    #[test]
    fn parse_retry_after_rejects_negative_header_seconds() {
        // A hostile "-5" must not saturate to 0 and trigger a tight retry loop.
        assert_eq!(parse_retry_after(Some("-5"), None), None);
    }

    #[test]
    fn parse_retry_after_rejects_nan_and_infinite_header_seconds() {
        assert_eq!(parse_retry_after(Some("NaN"), None), None);
        assert_eq!(parse_retry_after(Some("inf"), None), None);
    }

    #[test]
    fn parse_retry_after_falls_back_to_body_when_header_is_hostile() {
        let body = serde_json::json!({ "retry_after": 0.25 });
        assert_eq!(parse_retry_after(Some("-5"), Some(&body)), Some(250));
    }

    #[test]
    fn parse_retry_after_parses_huge_seconds_but_should_retry_after_suppresses_it() {
        // "1e12" seconds parses fine (no overflow/panic) but is far above the
        // 300s ceiling — execute() must not sleep for it.
        let ms = parse_retry_after(Some("1e12"), None).expect("huge finite value still parses");
        assert!(!should_retry_after(ms, MAX_RETRY_SLEEP_MS));
    }

    /// Answers every request with a 429 that asks to wait for `retry_after`.
    async fn limiting_server(retry_after: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let _ = stream.read(&mut request).await.unwrap();
                let response = format!(
                    "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {retry_after}\r\n\
                     Content-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        base_url
    }

    #[tokio::test]
    async fn caller_that_cannot_wait_is_told_how_long_discord_wants_it_to() {
        let base_url = limiting_server("40").await;
        let api = HttpDiscordApi::with_client(build_client(), "t".to_owned(), &base_url)
            .waiting_at_most(Duration::from_secs(3));

        let asked = tokio::time::timeout(Duration::from_secs(3), api.get_message("c1", "1"));

        let err = asked.await.expect("it must not wait").unwrap_err();
        assert_eq!(err.kind, ErrorKind::RateLimit);
        assert_eq!(err.retry_after_ms, Some(40_000));
    }

    #[test]
    fn should_retry_after_allows_up_to_300_seconds() {
        assert!(should_retry_after(300_000, MAX_RETRY_SLEEP_MS));
        assert!(!should_retry_after(300_001, MAX_RETRY_SLEEP_MS));
    }

    fn file_part(filename: &str) -> FilePart {
        FilePart {
            filename: filename.into(),
            bytes: bytes::Bytes::from_static(b"data"),
            content_type: "application/octet-stream".into(),
        }
    }

    #[test]
    fn build_send_payload_includes_message_reference_when_reply_to_is_some() {
        let req = SendRequest {
            channel_id: "c".into(),
            content: "hi".into(),
            reply_to: Some("42".into()),
            files: vec![],
            is_answer: false,
        };
        let payload = build_send_payload(&req);
        assert_eq!(
            payload,
            serde_json::json!({
                "content": "hi",
                "message_reference": { "message_id": "42" }
            })
        );
    }

    #[test]
    fn build_send_payload_marks_an_answer_for_the_gateway_event() {
        let req = SendRequest {
            channel_id: "c".into(),
            content: "hi".into(),
            reply_to: None,
            files: vec![],
            is_answer: true,
        };
        assert_eq!(
            build_send_payload(&req),
            serde_json::json!({ "content": "hi", "nonce": "discord-cli-answer" })
        );
        assert!(ANSWER_NONCE.len() <= 25, "Discord takes no longer nonce");
    }

    #[test]
    fn build_send_payload_omits_message_reference_key_when_reply_to_is_none() {
        let req = SendRequest {
            channel_id: "c".into(),
            content: "hi".into(),
            reply_to: None,
            files: vec![],
            is_answer: false,
        };
        let payload = build_send_payload(&req);
        assert_eq!(payload, serde_json::json!({ "content": "hi" }));
        assert!(payload.get("message_reference").is_none());
    }

    #[test]
    fn build_send_payload_omits_attachments_key_when_no_files() {
        let req = SendRequest {
            channel_id: "c".into(),
            content: "hi".into(),
            reply_to: None,
            files: vec![],
            is_answer: false,
        };
        assert!(build_send_payload(&req).get("attachments").is_none());
    }

    #[test]
    fn build_send_payload_includes_attachments_descriptor_when_files_present() {
        let req = SendRequest {
            channel_id: "c".into(),
            content: "caption".into(),
            reply_to: None,
            files: vec![file_part("a.png"), file_part("b.txt")],
            is_answer: false,
        };
        let payload = build_send_payload(&req);
        assert_eq!(
            payload,
            serde_json::json!({
                "content": "caption",
                "attachments": [
                    { "id": 0, "filename": "a.png" },
                    { "id": 1, "filename": "b.txt" }
                ]
            })
        );
    }

    #[test]
    fn build_send_payload_files_and_reply_coexist() {
        let req = SendRequest {
            channel_id: "c".into(),
            content: "caption".into(),
            reply_to: Some("42".into()),
            files: vec![file_part("a.png")],
            is_answer: false,
        };
        let payload = build_send_payload(&req);
        assert_eq!(
            payload,
            serde_json::json!({
                "content": "caption",
                "message_reference": { "message_id": "42" },
                "attachments": [ { "id": 0, "filename": "a.png" } ]
            })
        );
    }

    #[test]
    fn get_messages_url_includes_after_when_present() {
        let url = get_messages_url(API_BASE, "123", Some("456"), 50);
        assert_eq!(
            url,
            "https://discord.com/api/v10/channels/123/messages?limit=50&after=456"
        );
    }

    #[test]
    fn get_messages_url_omits_after_when_absent() {
        let url = get_messages_url(API_BASE, "123", None, 50);
        assert_eq!(
            url,
            "https://discord.com/api/v10/channels/123/messages?limit=50"
        );
    }

    #[test]
    fn sent_message_deserializes_from_full_discord_message_payload() {
        let json = r#"{
            "id": "999",
            "channel_id": "chan1",
            "author": {"id": "u1", "username": "bot", "bot": true},
            "content": "hello",
            "timestamp": "2024-01-01T00:00:00Z",
            "type": 0,
            "embeds": [],
            "attachments": []
        }"#;
        let sent: SentMessage = serde_json::from_str(json).unwrap();
        assert_eq!(sent.id, "999");
        assert_eq!(sent.channel_id, "chan1");
        assert_eq!(sent.timestamp, "2024-01-01T00:00:00Z");
        assert!(sent.attachments.is_empty());
    }

    #[test]
    fn deserialize_error_maps_json_parse_failure_to_api_kind_without_fallback() {
        // A malformed body must surface as an Api error, not silently fall back
        // to a default-constructed Message/SentMessage.
        let body = b"{ not valid json";
        let parse_err = serde_json::from_slice::<Message>(body).unwrap_err();
        let err = deserialize_error(body, &parse_err);
        assert_eq!(err.kind, ErrorKind::Api);
        assert!(
            err.message
                .contains("failed to deserialize Discord response")
        );
        assert!(err.message.contains("not valid json"));
    }

    #[test]
    fn errors_for_a_log_file_do_not_quote_the_response() {
        let api = HttpDiscordApi::new("t".to_owned()).without_bodies_in_errors();
        let body = br#"[{"content": "private words""#;
        let parse_err = serde_json::from_slice::<Message>(body).unwrap_err();
        let err = api.deserialize_error(body, &parse_err);
        assert_eq!(err.kind, ErrorKind::Api);
        assert!(!err.message.contains("private"), "{}", err.message);

        for (body, message) in [
            (
                r#"{"message":"private words","code":50001}"#,
                "Discord API returned 403 (code 50001)",
            ),
            (r#"{"code":"private words"}"#, "Discord API returned 403"),
            ("<html>\nprivate words", "Discord API returned 403"),
        ] {
            let err = api.status_error(403, body);
            assert_eq!(err.message, message);
            assert_eq!((err.kind, err.http_status), (ErrorKind::Auth, Some(403)));
        }
    }

    #[tokio::test]
    async fn network_errors_for_a_log_file_do_not_name_the_url() {
        let api = HttpDiscordApi::with_client(build_client(), "t".to_owned(), "http://[::1]:1")
            .without_bodies_in_errors();
        let body = serde_json::json!({});
        let call = api.create_interaction_response("5", "private-token", &body);
        let err = call.await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Network);
        assert!(!err.message.contains("private"), "{}", err.message);
    }

    #[test]
    fn deserialize_error_caps_body_snippet_to_200_chars_multibyte_safe() {
        // Multi-byte chars so a naive byte-index cap would panic on a
        // non-boundary split; `.chars().take(200)` must not.
        let long_body = "안".repeat(10_000);
        let parse_err = serde_json::from_slice::<Message>(long_body.as_bytes()).unwrap_err();
        let err = deserialize_error(long_body.as_bytes(), &parse_err);
        let snippet = err
            .message
            .split("body: ")
            .nth(1)
            .expect("message contains a body marker");
        assert_eq!(snippet.chars().count(), 200);
        assert_eq!(snippet, "안".repeat(200));
    }

    #[test]
    fn messages_deserialize_with_empty_content_and_unknown_fields() {
        let json = r#"[
            {
                "id": "1",
                "channel_id": "chan1",
                "type": 0,
                "author": {"id": "u1", "username": "alice", "bot": false},
                "content": "",
                "timestamp": "2024-01-01T00:00:00Z",
                "attachments": [{"id": "a1", "filename": "x.png", "size": 10, "url": "https://cdn.discordapp.com/attachments/1/a1/x.png"}],
                "embeds": []
            }
        ]"#;
        let messages: Vec<Message> = serde_json::from_str(json).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "");
        assert_eq!(messages[0].attachments.len(), 1);
        assert_eq!(messages[0].attachments[0].filename, "x.png");
    }

    #[test]
    fn create_thread_url_uses_channel_threads_endpoint_when_no_message_id() {
        let req = CreateThreadRequest {
            channel_id: "123".into(),
            name: "topic".into(),
            from_message_id: None,
        };
        assert_eq!(
            create_thread_url(API_BASE, &req),
            "https://discord.com/api/v10/channels/123/threads"
        );
    }

    #[test]
    fn create_thread_url_uses_message_threads_endpoint_when_message_id_present() {
        let req = CreateThreadRequest {
            channel_id: "123".into(),
            name: "topic".into(),
            from_message_id: Some("456".into()),
        };
        assert_eq!(
            create_thread_url(API_BASE, &req),
            "https://discord.com/api/v10/channels/123/messages/456/threads"
        );
    }

    #[test]
    fn get_channel_url_targets_channel_endpoint() {
        assert_eq!(
            get_channel_url("https://example.test/api", "123"),
            "https://example.test/api/channels/123"
        );
    }

    #[test]
    fn interaction_callback_url_targets_callback_endpoint() {
        let url = interaction_callback_url(API_BASE, "int1", "tok1");
        assert_eq!(
            url,
            "https://discord.com/api/v10/interactions/int1/tok1/callback"
        );
    }

    #[test]
    fn message_url_targets_message_endpoint() {
        let url = message_url(API_BASE, "chan1", "msg1");
        assert_eq!(
            url,
            "https://discord.com/api/v10/channels/chan1/messages/msg1"
        );
    }

    #[test]
    fn reaction_url_percent_encodes_a_unicode_emoji() {
        let url = reaction_url(API_BASE, "chan1", "msg1", "✅");
        assert_eq!(
            url,
            "https://discord.com/api/v10/channels/chan1/messages/msg1/reactions/%E2%9C%85/@me"
        );
    }

    #[test]
    fn reaction_url_keeps_a_custom_emoji_name_and_id() {
        let url = reaction_url(API_BASE, "chan1", "msg1", "party:123456");
        assert_eq!(
            url,
            "https://discord.com/api/v10/channels/chan1/messages/msg1/reactions/party:123456/@me"
        );
    }

    #[test]
    fn reaction_url_cannot_be_redirected_by_a_slash_in_the_emoji() {
        let url = reaction_url(API_BASE, "chan1", "msg1", "a/../../x");
        assert!(url.ends_with("/reactions/a%2F..%2F..%2Fx/@me"), "{url}");
    }

    #[test]
    fn reaction_error_names_the_missing_permissions_on_403() {
        let err = reaction_error(status_error(
            403,
            r#"{"message":"Missing Permissions","code":50013}"#,
        ));
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.http_status, Some(403));
        assert!(
            err.message.contains("Missing Permissions"),
            "{}",
            err.message
        );
        assert!(err.message.contains("Add Reactions"), "{}", err.message);
        assert!(
            err.message.contains("Read Message History"),
            "{}",
            err.message
        );
    }

    #[test]
    fn reaction_error_leaves_other_failures_unchanged() {
        let original = status_error(400, r#"{"message":"Unknown Emoji","code":10014}"#);
        assert_eq!(reaction_error(original.clone()), original);
    }

    #[test]
    fn build_create_thread_payload_contains_only_name() {
        let req = CreateThreadRequest {
            channel_id: "123".into(),
            name: "topic".into(),
            from_message_id: Some("456".into()),
        };
        let payload = build_create_thread_payload(&req);
        assert_eq!(payload, serde_json::json!({ "name": "topic" }));
    }

    #[test]
    fn created_thread_deserializes_with_required_fields_only() {
        let json = r#"{"id": "111", "name": "discussion"}"#;
        let thread: CreatedThread = serde_json::from_str(json).unwrap();
        assert_eq!(thread.id, "111");
        assert_eq!(thread.name, "discussion");
    }

    #[test]
    fn created_thread_deserialize_fails_when_name_is_missing() {
        let json = r#"{"id": "111"}"#;
        let result: Result<CreatedThread, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn messages_deserialize_with_attachments_key_absent_as_empty_vec() {
        let json = r#"[
            {
                "id": "1",
                "channel_id": "chan1",
                "type": 0,
                "author": {"id": "u1", "username": "alice", "bot": false},
                "content": "hi",
                "timestamp": "2024-01-01T00:00:00Z"
            }
        ]"#;
        let messages: Vec<Message> = serde_json::from_str(json).unwrap();
        assert!(messages[0].attachments.is_empty());
    }
}
