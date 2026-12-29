use std::time::Duration;

use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::models::{LlmConfig, TextTranslationResult};

/// A model request is allowed to take much longer than a normal translation
/// engine request, but it must never inherit the general client's lack of
/// timeouts or hold on to a dead connection indefinitely.
const LLM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LLM_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Error bodies can be arbitrarily large (and are often HTML from a proxy).
/// This is a character limit, not a byte limit: slicing UTF-8 by bytes can
/// panic in the middle of a non-ASCII character.
const ERROR_BODY_MAX_CHARS: usize = 500;

pub struct LlmTranslateClient {
    http: Client,
}

#[derive(Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: f32,
}

#[derive(Serialize, Deserialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LlmOutcomeKind {
    Success,
    InvalidUrl,
    MissingApiKey,
    Timeout,
    ConnectionFailed,
    HttpStatus,
    InvalidResponse,
}

/// Expected outcomes of a connection check. Failures are represented here
/// instead of through `Err`, so the UI never has to parse an error string (or
/// an `InvokeError` prefix) to tell a timeout apart from an HTTP error.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmCheckResult {
    pub ok: bool,
    pub kind: LlmOutcomeKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
}

#[derive(Debug)]
struct LlmFailure {
    kind: LlmOutcomeKind,
    message: String,
    http_status: Option<u16>,
}

impl LlmFailure {
    fn invalid_url(message: impl Into<String>) -> Self {
        Self {
            kind: LlmOutcomeKind::InvalidUrl,
            message: message.into(),
            http_status: None,
        }
    }

    fn invalid_response(message: impl Into<String>) -> Self {
        Self {
            kind: LlmOutcomeKind::InvalidResponse,
            message: message.into(),
            http_status: None,
        }
    }

    fn api_error(self) -> AppError {
        AppError::Api(self.message)
    }
}

impl From<LlmFailure> for LlmCheckResult {
    fn from(failure: LlmFailure) -> Self {
        Self {
            ok: false,
            kind: failure.kind,
            message: failure.message,
            http_status: failure.http_status,
        }
    }
}

impl LlmTranslateClient {
    pub fn new() -> AppResult<Self> {
        let http = Client::builder()
            .connect_timeout(LLM_CONNECT_TIMEOUT)
            .timeout(LLM_REQUEST_TIMEOUT)
            .build()
            .map_err(|error| {
                AppError::Api(format!(
                    "初始化大模型 HTTP 客户端失败：{}",
                    error.without_url()
                ))
            })?;
        Ok(Self { http })
    }

    pub async fn translate(
        &self,
        text: &str,
        from: &str,
        to: &str,
        config: &LlmConfig,
    ) -> AppResult<TextTranslationResult> {
        let from_label = lang_label(from);
        let to_label = lang_label(to);

        // Pick the prompt template based on whether the source language is
        // auto-detect. Each has its own user-configurable template, falling back
        // to the built-in default when empty. `{from}` and `{to}` placeholders
        // are substituted with the resolved language labels.
        let template = if from == "auto" {
            if config.auto_prompt.trim().is_empty() {
                crate::models::default_llm_auto_prompt()
            } else {
                config.auto_prompt.clone()
            }
        } else if config.prompt.trim().is_empty() {
            crate::models::default_llm_prompt()
        } else {
            config.prompt.clone()
        };
        let system_prompt = template
            .replace("{from}", from_label)
            .replace("{to}", to_label);

        let request = ChatRequest {
            model: config.model.clone(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: system_prompt,
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: text.to_string(),
                },
            ],
            temperature: 0.3,
        };

        let translated = self
            .send_chat_request(config, &request)
            .await
            .map_err(LlmFailure::api_error)?;

        Ok(TextTranslationResult {
            translated_text: translated,
            from_lang_detected: from.to_string(),
            alternatives: Vec::new(),
        })
    }

    /// Make a small, real chat-completions request using the supplied settings.
    /// This intentionally does not use the user's translation text or prompt
    /// templates. A successful HTTP response must still have the response shape
    /// the translation path expects; an otherwise successful HTML error page is
    /// not a working chat endpoint.
    pub async fn probe(&self, config: &LlmConfig) -> LlmCheckResult {
        let request = ChatRequest {
            model: config.model.clone(),
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: "Reply with OK.".to_string(),
            }],
            temperature: 0.0,
        };

        match self.send_chat_request(config, &request).await {
            Ok(_) => LlmCheckResult {
                ok: true,
                kind: LlmOutcomeKind::Success,
                message: "连接成功".to_string(),
                http_status: None,
            },
            Err(failure) => failure.into(),
        }
    }

    async fn send_chat_request(
        &self,
        config: &LlmConfig,
        request: &ChatRequest,
    ) -> Result<String, LlmFailure> {
        // Validate before even building the request. reqwest would otherwise
        // report these values as a send/connect error after a round through the
        // client, making a typo look like a network outage.
        let url = validate_llm_url(&config.base_url)?;
        let api_key = config.api_key.trim();
        if api_key.is_empty() {
            return Err(LlmFailure {
                kind: LlmOutcomeKind::MissingApiKey,
                message: "请先在设置中配置 API Key".into(),
                http_status: None,
            });
        }

        let response = self
            .http
            .post(url)
            .bearer_auth(api_key)
            .json(request)
            .send()
            .await
            .map_err(|error| transport_failure(error, TransportPhase::Send))?;

        let status = response.status();
        if status.is_success() {
            let body = response
                .text()
                .await
                .map_err(|error| transport_failure(error, TransportPhase::Read))?;
            return parse_chat_response(&body);
        }

        // Once a status has arrived it is the most useful diagnosis, even if
        // the server then drops the error body or that read times out.
        match read_error_preview(response).await {
            Ok(body) => Err(http_status_failure(status, &body, None)),
            Err(error) => Err(http_status_failure(
                status,
                "",
                Some(&error.without_url().to_string()),
            )),
        }
    }
}

async fn read_error_preview(mut response: reqwest::Response) -> reqwest::Result<String> {
    let max_bytes = ERROR_BODY_MAX_CHARS * 4;
    let mut bytes = Vec::with_capacity(max_bytes);
    while let Some(chunk) = response.chunk().await? {
        let take = chunk.len().min(max_bytes - bytes.len());
        bytes.extend_from_slice(&chunk[..take]);
        if bytes.len() == max_bytes {
            break;
        }
        let complete = match std::str::from_utf8(&bytes) {
            Err(error) if error.error_len().is_none() => &bytes[..error.valid_up_to()],
            _ => &bytes[..],
        };
        if String::from_utf8_lossy(complete).chars().count() >= ERROR_BODY_MAX_CHARS {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn validate_llm_url(raw: &str) -> Result<Url, LlmFailure> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(LlmFailure::invalid_url("API 地址无效：地址不能为空"));
    }
    // A bare UUID is syntactically a relative URL. Check it explicitly so a
    // pasted identifier gets a specific reason rather than a generic parse
    // error. Only the complete input is checked: a valid URL may legitimately
    // contain a UUID in its path or query string.
    if uuid::Uuid::parse_str(trimmed).is_ok() {
        return Err(LlmFailure::invalid_url(
            "API 地址无效：不能填写 UUID，请填写完整的 HTTP(S) 地址",
        ));
    }

    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(LlmFailure::invalid_url(
            "API 地址无效：请填写完整的 HTTP(S) 地址，不能使用相对路径",
        ));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(LlmFailure::invalid_url(
            "API 地址无效：仅支持 http:// 或 https:// 地址",
        ));
    }
    if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
        return Err(LlmFailure::invalid_url("API 地址无效：地址必须包含主机名"));
    }
    if rest.contains('\\') || rest.chars().any(char::is_control) {
        return Err(LlmFailure::invalid_url("API 地址无效：包含非法字符"));
    }
    Url::parse(trimmed).map_err(|_| LlmFailure::invalid_url("API 地址无效：请检查主机名和端口"))
}

fn parse_chat_response(body: &str) -> Result<String, LlmFailure> {
    let response: ChatResponse = serde_json::from_str(body)
        .map_err(|error| LlmFailure::invalid_response(format!("大模型响应格式错误：{error}")))?;
    let choice = response
        .choices
        .first()
        .ok_or_else(|| LlmFailure::invalid_response("大模型响应格式错误：没有 choices"))?;
    let content = choice.message.content.trim();
    if content.is_empty() {
        return Err(LlmFailure::invalid_response("大模型返回的内容为空"));
    }
    Ok(content.to_owned())
}

enum TransportPhase {
    Send,
    Read,
}

fn transport_failure(error: reqwest::Error, phase: TransportPhase) -> LlmFailure {
    let timed_out = error.is_timeout();
    let connect = error.is_connect();
    let detail = error.without_url().to_string();

    if timed_out {
        // A connect timeout is also a connect error. Check the timeout first
        // so it is always reported as a timeout, while still telling the user
        // whether establishing the connection or the request itself expired.
        let message = match phase {
            TransportPhase::Send if connect => format!(
                "请求超时：{} 秒内未能建立连接",
                LLM_CONNECT_TIMEOUT.as_secs()
            ),
            TransportPhase::Send => {
                format!("请求超时：{} 秒内未收到响应", LLM_REQUEST_TIMEOUT.as_secs())
            }
            TransportPhase::Read => format!(
                "请求超时：{} 秒内未收到完整响应",
                LLM_REQUEST_TIMEOUT.as_secs()
            ),
        };
        return LlmFailure {
            kind: LlmOutcomeKind::Timeout,
            message,
            http_status: None,
        };
    }

    let message = match phase {
        TransportPhase::Send if connect => format!("连接失败：{detail}"),
        TransportPhase::Send => format!("连接失败：请求发送失败：{detail}"),
        TransportPhase::Read => format!("连接失败：响应读取中断：{detail}"),
    };
    LlmFailure {
        kind: LlmOutcomeKind::ConnectionFailed,
        message,
        http_status: None,
    }
}

fn http_status_failure(status: StatusCode, body: &str, read_error: Option<&str>) -> LlmFailure {
    let mut message = format!("HTTP {}", status.as_u16());
    if let Some(reason) = status.canonical_reason() {
        message.push(' ');
        message.push_str(reason);
    }

    let detail = truncate_chars(body, ERROR_BODY_MAX_CHARS);
    if !detail.is_empty() {
        message.push('：');
        message.push_str(&detail);
    } else if let Some(error) = read_error {
        message.push_str("：读取错误响应失败（");
        message.push_str(error);
        message.push('）');
    }

    LlmFailure {
        kind: LlmOutcomeKind::HttpStatus,
        message,
        http_status: Some(status.as_u16()),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn lang_label(code: &str) -> &str {
    match code {
        "auto" => "auto-detect",
        "zh-CHS" => "Simplified Chinese",
        "zh-CHT" => "Traditional Chinese",
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "ru" => "Russian",
        "es" => "Spanish",
        _ => code,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    use super::*;

    fn test_client(request_ms: u64, connect_ms: u64) -> LlmTranslateClient {
        let http = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(connect_ms))
            .timeout(Duration::from_millis(request_ms))
            .build()
            .unwrap();
        LlmTranslateClient { http }
    }

    fn config_for(url: String) -> LlmConfig {
        LlmConfig {
            base_url: url,
            api_key: "test-key".to_string(),
            model: "test-model".to_string(),
            ..LlmConfig::default()
        }
    }

    fn read_http_request(stream: &mut TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut data = Vec::new();
        let mut buffer = [0_u8; 4096];
        let mut expected = None;

        while let Ok(read) = stream.read(&mut buffer) {
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);

            if expected.is_none() {
                if let Some(header_end) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
                    let content_length = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    expected = Some(header_end + 4 + content_length);
                }
            }

            if expected.is_some_and(|total| data.len() >= total) {
                break;
            }
        }
    }

    fn spawn_response(status: &str, body: impl Into<Vec<u8>>) -> String {
        let body = body.into();
        spawn_response_with_length(status, body.len(), body)
    }

    fn spawn_response_with_length(status: &str, length: usize, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let status = status.to_string();

        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                read_http_request(&mut stream);
                let headers = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(headers.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });

        format!("http://{address}/v1/chat/completions")
    }

    fn spawn_silent_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                read_http_request(&mut stream);
                // Hold the connection open without sending response headers.
                thread::sleep(Duration::from_millis(500));
            }
        });
        format!("http://{address}/v1/chat/completions")
    }

    fn closed_connection_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                read_http_request(&mut stream);
                // Closing without any status line makes the send fail after the
                // connection was established, without relying on how quickly
                // the OS rejects a SYN to an unused port.
                drop(stream);
            }
        });
        format!("http://{address}/v1/chat/completions")
    }

    #[test]
    fn production_client_has_the_required_time_budgets() {
        assert_eq!(LLM_CONNECT_TIMEOUT, Duration::from_secs(10));
        assert_eq!(LLM_REQUEST_TIMEOUT, Duration::from_secs(30));
    }

    #[test]
    fn validates_api_url_before_any_request() {
        let invalid = [
            "",
            "   ",
            "/v1/chat/completions",
            "v1/chat/completions",
            "api.openai.com/v1/chat/completions",
            "550e8400-e29b-41d4-a716-446655440000",
            "ftp://example.com/v1/chat/completions",
            "file:///tmp/chat.json",
            "http://",
            "https:///v1/chat/completions",
            "https:/example.com/v1/chat/completions",
            "http:example.com",
            r"https://\example.com/chat",
            "https://\n/v1/chat/completions",
        ];
        for raw in invalid {
            let failure = validate_llm_url(raw).expect_err(raw);
            assert_eq!(failure.kind, LlmOutcomeKind::InvalidUrl, "{raw}");
            assert!(failure.message.contains("API 地址无效"), "{raw}");
            assert!(failure.http_status.is_none());
        }

        assert_eq!(
            validate_llm_url("   ").unwrap_err().message,
            "API 地址无效：地址不能为空"
        );
        assert!(validate_llm_url("550e8400-e29b-41d4-a716-446655440000")
            .unwrap_err()
            .message
            .contains("UUID"));
    }

    #[test]
    fn accepts_absolute_http_urls_even_when_they_contain_an_uuid() {
        for raw in [
            "https://api.openai.com/v1/chat/completions",
            "  http://127.0.0.1:11434/v1/chat/completions  ",
            "HtTpS://[::1]:8443/v1/chat/completions",
            "https://example.com/v1/550e8400-e29b-41d4-a716-446655440000/chat",
            "https://example.com/v1/chat?request=550e8400-e29b-41d4-a716-446655440000",
        ] {
            let url = validate_llm_url(raw).unwrap_or_else(|_| panic!("{raw}"));
            assert!(matches!(url.scheme(), "http" | "https"));
            assert!(url.host_str().is_some());
        }
    }

    #[test]
    fn error_body_preview_counts_unicode_characters_not_bytes() {
        assert_eq!(truncate_chars("short", 500), "short");
        assert_eq!(truncate_chars(&"汉".repeat(499), 500), "汉".repeat(499));
        assert_eq!(truncate_chars(&"汉".repeat(500), 500), "汉".repeat(500));
        assert_eq!(truncate_chars(&"汉".repeat(501), 500), "汉".repeat(500));
        assert_eq!(truncate_chars(&"😀".repeat(501), 500), "😀".repeat(500));

        let mixed = format!("{}{}", "汉".repeat(499), "😀tail");
        let truncated = truncate_chars(&mixed, 500);
        assert_eq!(truncated.chars().count(), 500);
        assert!(truncated.ends_with('😀'));
    }

    #[test]
    fn http_failure_keeps_status_and_uses_a_bounded_unicode_preview() {
        let body = "错误".repeat(300);
        let failure = http_status_failure(StatusCode::SERVICE_UNAVAILABLE, &body, None);
        assert_eq!(failure.kind, LlmOutcomeKind::HttpStatus);
        assert_eq!(failure.http_status, Some(503));
        assert_eq!(
            failure.message,
            format!("HTTP 503 Service Unavailable：{}", "错误".repeat(250))
        );
        assert_eq!(
            failure
                .message
                .trim_start_matches("HTTP 503 Service Unavailable：")
                .chars()
                .count(),
            500
        );

        let read_failure =
            http_status_failure(StatusCode::UNAUTHORIZED, "", Some("connection reset"));
        assert_eq!(read_failure.kind, LlmOutcomeKind::HttpStatus);
        assert_eq!(read_failure.http_status, Some(401));
        assert!(read_failure.message.starts_with("HTTP 401 Unauthorized："));
        assert!(read_failure.message.contains("connection reset"));
    }

    #[tokio::test]
    async fn probe_succeeds_for_a_compatible_chat_response() {
        let url = spawn_response(
            "200 OK",
            r#"{"choices":[{"message":{"role":"assistant","content":"OK"}}]}"#,
        );
        let result = test_client(1000, 1000).probe(&config_for(url)).await;
        assert!(result.ok);
        assert_eq!(result.kind, LlmOutcomeKind::Success);
        assert_eq!(result.message, "连接成功");
        assert_eq!(result.http_status, None);
    }

    #[tokio::test]
    async fn probe_and_translation_reject_blank_content() {
        let client = test_client(1000, 1000);
        for content in ["", "  \n\t"] {
            let body = serde_json::json!({
                "choices": [{"message": {"role": "assistant", "content": content}}]
            })
            .to_string();
            let mut config = config_for(spawn_response("200 OK", body.as_bytes()));
            let result = client.probe(&config).await;
            assert_eq!(result.kind, LlmOutcomeKind::InvalidResponse);
            config.base_url = spawn_response("200 OK", body);
            let error = client
                .translate("Hello", "en", "zh-CHS", &config)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(&result.message));
        }
    }

    #[tokio::test]
    async fn probe_and_translation_require_a_key_before_sending() {
        let client = test_client(1000, 1000);
        let mut config = config_for("http://127.0.0.1:0/v1/chat/completions".into());
        for key in ["", "  "] {
            config.api_key = key.into();
            let result = client.probe(&config).await;
            assert!(!result.ok);
            assert_eq!(result.kind, LlmOutcomeKind::MissingApiKey);
            assert!(result.message.contains("API Key"));
            let error = client
                .translate("Hello", "en", "zh-CHS", &config)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(&result.message));
        }
    }

    #[tokio::test]
    async fn error_preview_does_not_require_the_rest_of_the_body() {
        for preview in ["x".repeat(500), "😀".repeat(500), "汉".repeat(500)] {
            let mut body = preview.as_bytes().to_vec();
            body.push(0xf0);
            let url = spawn_response_with_length("503 Service Unavailable", 10_000, body);
            let result = test_client(1000, 1000).probe(&config_for(url)).await;
            assert_eq!(result.http_status, Some(503));
            assert_eq!(
                result.message,
                format!("HTTP 503 Service Unavailable：{preview}")
            );
        }
    }

    #[tokio::test]
    async fn probe_reports_http_status_and_truncated_unicode_body() {
        let body = "错误".repeat(300);
        let url = spawn_response("503 Service Unavailable", body);
        let result = test_client(1000, 1000).probe(&config_for(url)).await;
        assert!(!result.ok);
        assert_eq!(result.kind, LlmOutcomeKind::HttpStatus);
        assert_eq!(result.http_status, Some(503));
        assert_eq!(
            result.message,
            format!("HTTP 503 Service Unavailable：{}", "错误".repeat(250))
        );
    }

    #[tokio::test]
    async fn probe_rejects_a_successful_response_of_the_wrong_shape() {
        let url = spawn_response("200 OK", b"<html>not an API</html>".to_vec());
        let result = test_client(1000, 1000).probe(&config_for(url)).await;
        assert!(!result.ok);
        assert_eq!(result.kind, LlmOutcomeKind::InvalidResponse);
        assert!(result.message.contains("响应格式错误"));

        let url = spawn_response("200 OK", br#"{"choices":[]}"#.to_vec());
        let result = test_client(1000, 1000).probe(&config_for(url)).await;
        assert!(!result.ok);
        assert_eq!(result.kind, LlmOutcomeKind::InvalidResponse);
        assert!(result.message.contains("没有 choices"));
    }

    #[tokio::test]
    async fn probe_distinguishes_a_timeout_from_an_interrupted_connection() {
        let timed_out = test_client(80, 80)
            .probe(&config_for(spawn_silent_server()))
            .await;
        assert_eq!(timed_out.kind, LlmOutcomeKind::Timeout);
        assert!(timed_out.message.starts_with("请求超时"));
        assert_eq!(timed_out.http_status, None);

        let refused = test_client(10_000, 2_000)
            .probe(&config_for(closed_connection_url()))
            .await;
        assert_eq!(
            refused.kind,
            LlmOutcomeKind::ConnectionFailed,
            "{}",
            refused.message
        );
        assert!(refused.message.starts_with("连接失败"));
        assert_eq!(refused.http_status, None);
    }

    #[tokio::test]
    async fn translation_uses_the_shared_request_path() {
        let url = spawn_response(
            "200 OK",
            r#"{"choices":[{"message":{"role":"assistant","content":"你好，世界"}}]}"#,
        );
        let result = test_client(1000, 1000)
            .translate("Hello, world", "en", "zh-CHS", &config_for(url))
            .await
            .unwrap();
        assert_eq!(result.translated_text, "你好，世界");

        let invalid = config_for("550e8400-e29b-41d4-a716-446655440000".into());
        let failure = test_client(1000, 1000)
            .translate("Hello", "en", "zh-CHS", &invalid)
            .await
            .unwrap_err();
        assert!(failure.to_string().contains("API 地址无效"));
    }
}
