use std::ffi::c_void;
use std::ptr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_STATUS_CODE,
};

use crate::system::ai_config::{base64_encode, SecretKey};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl MessageContent {
    pub fn as_text(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    ContentPart::ImageUrl { .. } | ContentPart::InputAudio { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrlData },
    InputAudio { input_audio: InputAudioData },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputAudioData {
    pub data: String,
    pub format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageUrlData {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<MessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: Some(MessageContent::Text(text.into())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(MessageContent::Text(text.into())),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user_multimodal(text: impl Into<String>, jpeg_data_uri: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(MessageContent::Parts(vec![
                ContentPart::Text { text: text.into() },
                ContentPart::ImageUrl {
                    image_url: ImageUrlData {
                        url: jpeg_data_uri.into(),
                    },
                },
            ])),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user_audio(text: impl Into<String>, wav_b64: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(MessageContent::Parts(vec![
                ContentPart::Text { text: text.into() },
                ContentPart::InputAudio {
                    input_audio: InputAudioData {
                        data: wav_b64.into(),
                        format: "wav".to_string(),
                    },
                },
            ])),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(MessageContent::Text(content.into())),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolFunctionDef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFunctionDef {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Serialize)]
pub struct ChatRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [ChatMessage],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<&'a [ToolDefinition]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<&'a str>,
    pub temperature: f32,
    pub max_tokens: u32,
}

#[derive(Debug, Clone)]
pub struct LlmReply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    usage: Option<TokenUsage>,
}

#[derive(Debug, Clone, Deserialize)]
struct TokenUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ApiResponse {
    choices: Option<Vec<ApiChoice>>,
    error: Option<ApiError>,
    usage: Option<TokenUsage>,
}

#[derive(Debug, Deserialize)]
struct ApiChoice {
    message: ApiMessage,
}

#[derive(Debug, Deserialize)]
struct ApiMessage {
    content: Option<serde_json::Value>,
    tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TranscriptionResponse {
    text: Option<String>,
    error: Option<ApiError>,
}

#[derive(Debug, Deserialize)]
struct ModelsListResponse {
    data: Option<Vec<ModelEntry>>,
    error: Option<ApiError>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
    architecture: Option<ModelArch>,
}

#[derive(Debug, Deserialize)]
struct ModelArch {
    input_modalities: Option<Vec<String>>,
}

/// Pooled WinHTTP TLS client (reuses session handle across multi-turn agent loops).
pub struct LlmClient {
    session: isize,
}

impl LlmClient {
    pub fn new() -> Result<Self, String> {
        let ua: Vec<u16> = "mac-style-neo/1.0\0".encode_utf16().collect();
        unsafe {
            let session = WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if session.is_null() {
                return Err("WinHttpOpen failed".to_string());
            }
            let _ = WinHttpSetTimeouts(session, 3000, 3000, 5000, 20000);
            Ok(Self {
                session: session as isize,
            })
        }
    }

    pub fn chat_completion(
        &self,
        endpoint_url: &str,
        api_key: &SecretKey,
        req: &ChatRequest<'_>,
    ) -> Result<LlmReply, String> {
        if api_key.is_empty() {
            return Err("No API key configured. Open Neo setup to add your Groq API key.".into());
        }
        let body = serde_json::to_vec(req).map_err(|e| format!("json serialize: {e}"))?;
        let headers = format!(
            "Authorization: Bearer {}\r\nContent-Type: application/json\r\nHTTP-Referer: https://github.com/Raj-nandan/mac-style\r\nX-Title: mac-style\r\n",
            api_key.expose()
        );

        let started = std::time::Instant::now();
        let reply = self
            .request_with_retry("POST", endpoint_url, &headers, &body)
            .and_then(|bytes| parse_chat_response(&String::from_utf8_lossy(&bytes)));
        let usage = reply.as_ref().ok().and_then(|reply| reply.usage.as_ref());
        log_model_usage("chat", endpoint_url, req.model, started, reply.is_ok(), usage);
        reply
    }

    pub fn list_models(&self, chat_endpoint: &str, api_key: &SecretKey) -> Result<Vec<String>, String> {
        if api_key.is_empty() {
            return Err("No API key configured.".into());
        }
        let url = derive_models_url(chat_endpoint);
        let headers = format!("Authorization: Bearer {}\r\n", api_key.expose());
        let resp_bytes = self.request_with_retry("GET", &url, &headers, &[])?;
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        parse_models_response(&resp_str)
    }

    pub fn list_free_audio_models(
        &self,
        chat_endpoint: &str,
        api_key: &SecretKey,
    ) -> Result<Vec<String>, String> {
        if api_key.is_empty() {
            return Err("No API key configured.".into());
        }
        let url = derive_models_url(chat_endpoint);
        let headers = format!("Authorization: Bearer {}\r\n", api_key.expose());
        let (status, _, resp_bytes) = self.request_once("GET", &url, &headers, &[])?;
        if !(200..300).contains(&status) {
            let snippet: String = String::from_utf8_lossy(&resp_bytes).chars().take(240).collect();
            return Err(format!("HTTP {status}: {snippet}"));
        }
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        parse_free_audio_models_response(&resp_str)
    }

    pub fn transcribe_wav_via_chat(
        &self,
        chat_endpoint: &str,
        api_key: &SecretKey,
        model: &str,
        prompt: &str,
        wav_bytes: &[u8],
    ) -> Result<String, String> {
        if api_key.is_empty() {
            return Err("No API key configured.".into());
        }
        let msg = ChatMessage::user_audio(prompt, base64_encode(wav_bytes));
        let msgs = [msg];
        let req = ChatRequest {
            model,
            messages: &msgs,
            tools: None,
            tool_choice: None,
            temperature: 0.0,
            max_tokens: 180,
        };
        let body = serde_json::to_vec(&req).map_err(|e| format!("json serialize: {e}"))?;
        let headers = format!(
            "Authorization: Bearer {}\r\nContent-Type: application/json\r\nHTTP-Referer: https://github.com/Raj-nandan/mac-style\r\nX-Title: mac-style\r\n",
            api_key.expose()
        );
        let started = std::time::Instant::now();
        super::trace::log("stt_model_attempt", format_args!("model={model:?} route=openrouter_audio"));
        let (status, _, resp_bytes) = self.request_once("POST", chat_endpoint, &headers, &body)?;
        if !(200..300).contains(&status) {
            let snippet: String = String::from_utf8_lossy(&resp_bytes).chars().take(240).collect();
            return Err(format!("HTTP {status}: {snippet}"));
        }
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        let parsed = parse_chat_response(&resp_str)?;
        log_model_usage("stt", chat_endpoint, model, started, true, parsed.usage.as_ref());
        Ok(parsed
            .text
            .trim()
            .trim_matches('"')
            .trim()
            .to_string())
    }

    #[allow(dead_code)]
    pub fn transcribe_wav(
        &self,
        endpoint_url: &str,
        api_key: &SecretKey,
        model: &str,
        prompt: &str,
        language: Option<&str>,
        wav_bytes: &[u8],
    ) -> Result<String, String> {
        if api_key.is_empty() {
            return Err("No API key configured.".into());
        }
        let boundary = "----MacStyleNeoBoundary7f9a2c";
        let body = build_multipart_wav(boundary, model, prompt, language, wav_bytes);
        let headers = format!(
            "Authorization: Bearer {}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\n",
            api_key.expose()
        );

        super::trace::log("stt_model_attempt", format_args!("model={model:?} route=groq_audio"));
        let (status, _, resp_bytes) = self.request_once("POST", endpoint_url, &headers, &body)?;
        if !(200..300).contains(&status) {
            let snippet: String = String::from_utf8_lossy(&resp_bytes).chars().take(240).collect();
            return Err(format!("HTTP {status}: {snippet}"));
        }
        let parsed: TranscriptionResponse = serde_json::from_slice(&resp_bytes)
            .map_err(|e| format!("whisper json parse: {e}"))?;
        if let Some(err) = parsed.error {
            return Err(err.message.unwrap_or_else(|| "whisper API error".into()));
        }
        Ok(parsed.text.unwrap_or_default().trim().to_string())
    }

    fn request_with_retry(
        &self,
        verb: &str,
        url: &str,
        headers: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, String> {
        let mut attempt = 0u32;
        loop {
            match self.request_once(verb, url, headers, body) {
                Ok((status, raw_headers, resp)) => {
                    if (200..300).contains(&status) {
                        return Ok(resp);
                    }
                    if (status == 429 || status == 503) && attempt < 2 {
                        attempt += 1;
                        let body_text = String::from_utf8_lossy(&resp);
                        let wait_ms = parse_retry_after_ms(&raw_headers)
                            .or_else(|| parse_body_retry_ms(&body_text))
                            .unwrap_or(1500 * attempt as u64);
                        if wait_ms <= 6_500 {
                            std::thread::sleep(Duration::from_millis(wait_ms + 300));
                            continue;
                        }
                    }
                    let snippet: String = String::from_utf8_lossy(&resp).chars().take(240).collect();
                    return Err(format!("HTTP {status}: {snippet}"));
                }
                Err(e) => {
                    if attempt < 1 {
                        attempt += 1;
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    }

    fn request_once(
        &self,
        verb: &str,
        url: &str,
        headers: &str,
        body: &[u8],
    ) -> Result<(u32, String, Vec<u8>), String> {
        let attempt = super::trace::http_attempt();
        let started = std::time::Instant::now();
        let result = self.request_once_inner(verb, url, headers, body);
        if let Some(attempt) = attempt {
            let status = result.as_ref().ok().map(|(status, _, _)| *status);
            super::trace::log("http_attempt", format_args!(
                "attempt={attempt} provider={} method={verb} status={status:?} duration_ms={}",
                trace_provider(url), started.elapsed().as_millis()
            ));
        }
        result
    }

    fn request_once_inner(
        &self,
        verb: &str,
        url: &str,
        headers: &str,
        body: &[u8],
    ) -> Result<(u32, String, Vec<u8>), String> {
        if !url.starts_with("https://") {
            return Err("Only HTTPS endpoints are permitted for API requests".into());
        }
        let parsed = crack_https_url(url)?;
        let host_w: Vec<u16> = parsed.host.encode_utf16().chain(Some(0)).collect();
        let path_w: Vec<u16> = parsed.path.encode_utf16().chain(Some(0)).collect();
        let verb_w: Vec<u16> = format!("{verb}\0").encode_utf16().collect();
        let headers_w: Vec<u16> = headers.encode_utf16().chain(Some(0)).collect();

        unsafe {
            let session = self.session as *mut c_void;
            let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), parsed.port, 0);
            if connect.is_null() {
                return Err("WinHttpConnect failed".into());
            }
            struct HandleGuard(*mut c_void);
            impl Drop for HandleGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            let _ = WinHttpCloseHandle(self.0);
                        }
                    }
                }
            }
            let _conn_guard = HandleGuard(connect);

            let request = WinHttpOpenRequest(
                connect,
                PCWSTR(verb_w.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            if request.is_null() {
                return Err("WinHttpOpenRequest failed".into());
            }
            let _req_guard = HandleGuard(request);

            // Prevent leaking Authorization: Bearer header via HTTP redirects.
            let disable_flag = WINHTTP_DISABLE_REDIRECTS;
            let _ = WinHttpSetOption(
                Some(request),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(std::slice::from_raw_parts(
                    (&disable_flag as *const u32) as *const u8,
                    std::mem::size_of::<u32>(),
                )),
            );

            let body_ptr = if body.is_empty() {
                None
            } else {
                Some(body.as_ptr() as *const c_void)
            };
            WinHttpSendRequest(
                request,
                Some(&headers_w[..headers_w.len() - 1]),
                body_ptr,
                body.len() as u32,
                body.len() as u32,
                0,
            )
            .map_err(|e| format!("WinHttpSendRequest: {e}"))?;

            WinHttpReceiveResponse(request, ptr::null_mut())
                .map_err(|e| format!("WinHttpReceiveResponse: {e}"))?;

            let mut status: u32 = 0;
            let mut status_size = std::mem::size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | 0x20000000, // WINHTTP_QUERY_FLAG_NUMBER
                PCWSTR::null(),
                Some((&mut status as *mut u32) as *mut c_void),
                &mut status_size,
                ptr::null_mut(),
            );

            let raw_headers = query_raw_headers(request);

            let mut out = Vec::new();
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(request, &mut avail).is_err() || avail == 0 {
                    break;
                }
                let mut buf = vec![0u8; avail as usize];
                let mut read: u32 = 0;
                if WinHttpReadData(request, buf.as_mut_ptr() as *mut c_void, avail, &mut read).is_err()
                    || read == 0
                {
                    break;
                }
                buf.truncate(read as usize);
                out.extend_from_slice(&buf);
            }

            Ok((status, raw_headers, out))
        }
    }
}

impl Drop for LlmClient {
    fn drop(&mut self) {
        if self.session != 0 {
            unsafe {
                let _ = WinHttpCloseHandle(self.session as *mut c_void);
            }
        }
    }
}

unsafe fn query_raw_headers(request: *mut c_void) -> String {
    let mut size: u32 = 0;
    let _ = WinHttpQueryHeaders(
        request,
        WINHTTP_QUERY_RAW_HEADERS_CRLF,
        PCWSTR::null(),
        None,
        &mut size,
        ptr::null_mut(),
    );
    if size == 0 {
        return String::new();
    }
    let mut wbuf = vec![0u16; (size as usize / 2) + 1];
    if WinHttpQueryHeaders(
        request,
        WINHTTP_QUERY_RAW_HEADERS_CRLF,
        PCWSTR::null(),
        Some(wbuf.as_mut_ptr() as *mut c_void),
        &mut size,
        ptr::null_mut(),
    )
    .is_ok()
    {
        let len = (size as usize / 2).min(wbuf.len());
        String::from_utf16_lossy(&wbuf[..len])
    } else {
        String::new()
    }
}

struct CrackedUrl {
    host: String,
    port: u16,
    path: String,
}

fn crack_https_url(url: &str) -> Result<CrackedUrl, String> {
    let wide: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 1024];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&wide[..wide.len() - 1], 0, &mut comps)
            .map_err(|e| format!("WinHttpCrackUrl: {e}"))?;
    }
    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let path = if comps.dwUrlPathLength > 0 {
        String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize])
    } else {
        "/".to_string()
    };
    let port = if comps.nPort == 0 { 443 } else { comps.nPort };
    Ok(CrackedUrl { host, port, path })
}

fn parse_retry_after_ms(raw_headers: &str) -> Option<u64> {
    for line in raw_headers.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("retry-after:") {
            if let Ok(secs) = rest.trim().parse::<f64>() {
                return Some((secs.max(0.2) * 1000.0) as u64);
            }
        }
    }
    None
}

fn parse_body_retry_ms(body: &str) -> Option<u64> {
    let lower = body.to_ascii_lowercase();
    let idx = lower.find("try again in ")?;
    let rest = &lower[idx + "try again in ".len()..];
    let num_end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    let secs = rest[..num_end].parse::<f64>().ok()?;
    Some((secs.max(0.3) * 1000.0) as u64)
}

pub fn build_multipart_wav(
    boundary: &str,
    model: &str,
    prompt: &str,
    language: Option<&str>,
    wav_bytes: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);
    let append_field = |buf: &mut Vec<u8>, name: &str, val: &str| {
        buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        buf.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n").as_bytes(),
        );
    };
    append_field(&mut body, "model", model);
    if !prompt.is_empty() {
        append_field(&mut body, "prompt", prompt);
    }
    if let Some(lang) = language.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto")) {
        append_field(&mut body, "language", lang);
    }
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"voice.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

pub fn derive_models_url(chat_endpoint: &str) -> String {
    let trimmed = chat_endpoint.trim_end_matches('/');
    if let Some(base) = trimmed.strip_suffix("/chat/completions") {
        format!("{base}/models")
    } else {
        format!("{trimmed}/models")
    }
}

pub fn parse_models_response(raw_json: &str) -> Result<Vec<String>, String> {
    let parsed: ModelsListResponse =
        serde_json::from_str(raw_json).map_err(|e| format!("models json parse: {e}"))?;
    if let Some(err) = parsed.error {
        return Err(err.message.unwrap_or_else(|| "models API error".into()));
    }
    let ids = parsed
        .data
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.id)
        .collect();
    Ok(ids)
}

pub fn parse_free_audio_models_response(raw_json: &str) -> Result<Vec<String>, String> {
    let parsed: ModelsListResponse =
        serde_json::from_str(raw_json).map_err(|e| format!("models json parse: {e}"))?;
    if let Some(err) = parsed.error {
        return Err(err.message.unwrap_or_else(|| "models API error".into()));
    }
    let mut out: Vec<String> = parsed
        .data
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.id == "openrouter/free" || m.id.ends_with(":free"))
        .filter(|m| {
            m.architecture
                .as_ref()
                .and_then(|a| a.input_modalities.as_ref())
                .map(|mods| mods.iter().any(|x| x.eq_ignore_ascii_case("audio")))
                .unwrap_or(false)
        })
        .map(|m| m.id)
        .collect();
    out.dedup();
    Ok(out)
}

fn trace_provider(url: &str) -> &'static str {
    match crack_https_url(url).ok().as_ref().map(|url| url.host.as_str()) {
        Some("api.groq.com") => "groq",
        Some("openrouter.ai") => "openrouter",
        _ => "custom",
    }
}

fn log_model_usage(
    kind: &str,
    url: &str,
    model: &str,
    started: std::time::Instant,
    ok: bool,
    usage: Option<&TokenUsage>,
) {
    super::trace::record_reported_tokens(usage.and_then(|usage| usage.total_tokens));
    super::trace::log("model_finished", format_args!(
        "kind={kind} provider={} model={model:?} ok={ok} duration_ms={} input_tokens={:?} output_tokens={:?} total_tokens={:?}",
        trace_provider(url),
        started.elapsed().as_millis(),
        usage.and_then(|usage| usage.prompt_tokens),
        usage.and_then(|usage| usage.completion_tokens),
        usage.and_then(|usage| usage.total_tokens),
    ));
}

pub fn parse_chat_response(raw_json: &str) -> Result<LlmReply, String> {
    let parsed: ApiResponse =
        serde_json::from_str(raw_json).map_err(|e| format!("response json parse: {e}"))?;
    if let Some(err) = parsed.error {
        return Err(err.message.unwrap_or_else(|| "API error".into()));
    }
    let choice = parsed
        .choices
        .and_then(|mut c| if c.is_empty() { None } else { Some(c.remove(0)) })
        .ok_or_else(|| "empty choices in response".to_string())?;

    let text = match &choice.message.content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };

    if let Some(calls) = choice.message.tool_calls {
        if !calls.is_empty() {
            return Ok(LlmReply {
                text,
                tool_calls: calls,
                usage: parsed.usage,
            });
        }
    }

    // Fallback: extract inline JSON tool call if a free model emits it inside content.
    if let Some(call) = extract_inline_tool_call(&text) {
        return Ok(LlmReply {
            text: String::new(),
            tool_calls: vec![call],
            usage: parsed.usage,
        });
    }

    Ok(LlmReply {
        text,
        tool_calls: Vec::new(),
        usage: parsed.usage,
    })
}

fn extract_inline_tool_call(text: &str) -> Option<ToolCall> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let slice = &text[start..=end];
    let val: serde_json::Value = serde_json::from_str(slice).ok()?;
    let name = val
        .get("name")
        .or_else(|| val.get("tool"))
        .and_then(|v| v.as_str())?
        .to_string();
    let args = val
        .get("arguments")
        .or_else(|| val.get("args"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    Some(ToolCall {
        id: "inline_0".to_string(),
        kind: "function".to_string(),
        function: ToolCallFunction {
            name,
            arguments: args.to_string(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_optional_provider_usage_on_text_and_tool_replies() {
        let text = parse_chat_response(
            r#"{"choices":[{"message":{"content":"hello"}}]}"#,
        ).unwrap();
        assert!(text.usage.is_none());

        let tool = parse_chat_response(
            r#"{"choices":[{"message":{"tool_calls":[{"id":"call_1","type":"function","function":{"name":"test","arguments":"{}"}}]}}],"usage":{"prompt_tokens":10,"total_tokens":12}}"#,
        ).unwrap();
        let usage = tool.usage.unwrap();
        assert_eq!(usage.prompt_tokens, Some(10));
        assert_eq!(usage.completion_tokens, None);
        assert_eq!(usage.total_tokens, Some(12));
    }

    #[test]
    fn parses_structured_tool_call() {
        let json = r#"{
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "run_actions", "arguments": "{\"steps\":[]}" }
                    }]
                }
            }]
        }"#;
        let reply = parse_chat_response(json).expect("parse");
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].function.name, "run_actions");
    }

    #[test]
    fn parses_inline_json_fallback_tool_call() {
        let json = r#"{
            "choices": [{
                "message": {
                    "content": "```json\n{\"name\": \"show_text_widget\", \"arguments\": {\"id\": \"reply\", \"text\": \"Hi\"}}\n```"
                }
            }]
        }"#;
        let reply = parse_chat_response(json).expect("parse fallback");
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].function.name, "show_text_widget");
    }

    #[test]
    fn multipart_contains_wav_model_and_optional_language() {
        let with_lang =
            build_multipart_wav("BND", "whisper-large-v3-turbo", "Agent name: Neo.", Some("en"), b"RIFF");
        let text_en = String::from_utf8_lossy(&with_lang);
        assert!(text_en.contains("whisper-large-v3-turbo"));
        assert!(text_en.contains("name=\"language\"\r\n\r\nen\r\n"));
        assert!(text_en.contains("RIFF"));

        let auto = build_multipart_wav("BND", "whisper-large-v3-turbo", "", Some("auto"), b"RIFF");
        let text_auto = String::from_utf8_lossy(&auto);
        assert!(!text_auto.contains("name=\"language\""));
    }

    #[test]
    fn derives_and_parses_models_endpoint() {
        assert_eq!(
            derive_models_url("https://api.groq.com/openai/v1/chat/completions"),
            "https://api.groq.com/openai/v1/models"
        );
        let ids = parse_models_response(r#"{"data":[{"id":"llama-3.1-8b-instant"},{"id":"qwen/qwen3.8-27b"}]}"#)
            .expect("models");
        assert_eq!(ids, vec!["llama-3.1-8b-instant", "qwen/qwen3.8-27b"]);
    }

    #[test]
    fn parses_free_audio_models_and_serializes_input_audio() {
        let json = r#"{
            "data": [
                {"id": "openai/gpt-4o-audio", "architecture": {"input_modalities": ["text", "audio"]}},
                {"id": "google/gemma-3-27b-it:free", "architecture": {"input_modalities": ["text", "image"]}},
                {"id": "nvidia/nemotron-3-nano-omni:free", "architecture": {"input_modalities": ["text", "audio", "image"]}}
            ]
        }"#;
        let free_audio = parse_free_audio_models_response(json).expect("free audio");
        assert_eq!(free_audio, vec!["nvidia/nemotron-3-nano-omni:free"]);

        let msg = ChatMessage::user_audio("Transcribe", "UklGRg==");
        let serialized = serde_json::to_string(&msg).expect("serialize");
        assert!(serialized.contains("\"type\":\"input_audio\""));
        assert!(serialized.contains("\"format\":\"wav\""));
    }
}
