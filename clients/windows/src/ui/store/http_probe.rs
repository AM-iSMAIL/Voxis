//! Key verification, header sanitization, bounded WinHTTP transport, and provider model discovery.

use std::collections::BTreeSet;

use serde_json::Value;

use super::provider_by_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyVerdict {
    Valid,
    Limited,
    Refused,
    Unreachable,
    NotVerified,
}

impl KeyVerdict {
    pub fn saves(self) -> bool {
        matches!(self, KeyVerdict::Valid | KeyVerdict::Limited | KeyVerdict::NotVerified)
    }

    pub fn message(self) -> &'static str {
        match self {
            KeyVerdict::Valid => "Key checked and saved in Windows Credential Manager.",
            KeyVerdict::Limited => {
                "Key accepted and saved, but the company says it is over its limit or out of credit."
            }
            KeyVerdict::Refused => "The company refused this key. Check it and paste it again.",
            KeyVerdict::Unreachable => "Could not check the key (no connection?). Save it anyway, or try again.",
            KeyVerdict::NotVerified => {
                "Saved in Windows Credential Manager, not verified: your custom base URL could not confirm the key."
            }
        }
    }
}

pub fn key_verdict_from_status(status: Option<u32>, custom: bool) -> KeyVerdict {
    match status {
        None => {
            if custom {
                KeyVerdict::NotVerified
            } else {
                KeyVerdict::Unreachable
            }
        }
        Some(200..=299) => KeyVerdict::Valid,
        Some(401 | 403) => KeyVerdict::Refused,
        Some(402 | 429) => KeyVerdict::Limited,
        Some(400) if !custom => KeyVerdict::Refused,
        Some(_) => {
            if custom {
                KeyVerdict::NotVerified
            } else {
                KeyVerdict::Unreachable
            }
        }
    }
}

pub fn sanitize_api_key(raw: &str) -> Result<&str, String> {
    let k = raw.trim();
    if k.is_empty() {
        return Err("API key is empty.".into());
    }
    if k.bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t'))
    {
        return Err("API key contains invalid control or newline characters.".into());
    }
    Ok(k)
}

pub(super) fn validate_http_headers(headers: &str) -> Result<(), String> {
    if headers.bytes().any(|b| b == 0) {
        return Err("HTTP headers contain NUL byte".into());
    }
    if headers.is_empty() {
        return Ok(());
    }
    for line in headers.split("\r\n") {
        if line.is_empty() {
            continue;
        }
        if line.contains('\r') || line.contains('\n') {
            return Err("HTTP header line contains stray CR/LF".into());
        }
        let Some((name, val)) = line.split_once(':') else {
            return Err("malformed HTTP header line".into());
        };
        let valid_name = !name.is_empty()
            && name.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'!' | b'#'
                            | b'$'
                            | b'%'
                            | b'&'
                            | b'\''
                            | b'*'
                            | b'+'
                            | b'-'
                            | b'.'
                            | b'^'
                            | b'_'
                            | b'`'
                            | b'|'
                            | b'~'
                    )
            });
        if !valid_name {
            return Err(format!("invalid HTTP header name: {name}"));
        }
        if val.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0 || b == 0x7f) {
            return Err("HTTP header value contains invalid control characters".into());
        }
    }
    Ok(())
}

pub(super) fn bounded_winhttp_timeout_ms(timeout_ms: i32) -> i32 {
    // WinHttp treats 0 as infinite timeout; keep every phase bounded.
    timeout_ms.clamp(500, 15_000)
}

#[cfg(windows)]
pub fn check_api_key_http(provider: &str, key: &str) -> KeyVerdict {
    if key.trim().is_empty() {
        return KeyVerdict::Unreachable;
    }
    let Ok(k) = sanitize_api_key(key) else {
        return KeyVerdict::Refused;
    };
    let (host, path, hdr) = match provider {
        "OpenAI" => ("api.openai.com", "/v1/models", format!("Authorization: Bearer {k}\r\n")),
        "Anthropic" => (
            "api.anthropic.com",
            "/v1/models",
            format!("x-api-key: {k}\r\nanthropic-version: 2023-06-01\r\n"),
        ),
        "Gemini" => (
            "generativelanguage.googleapis.com",
            "/v1beta/models",
            format!("x-goog-api-key: {k}\r\n"),
        ),
        "OpenRouter" => ("openrouter.ai", "/api/v1/key", format!("Authorization: Bearer {k}\r\n")),
        "DeepSeek" => ("api.deepseek.com", "/models", format!("Authorization: Bearer {k}\r\n")),
        "NVIDIA" => (
            "integrate.api.nvidia.com",
            "/v1/models",
            format!("Authorization: Bearer {k}\r\n"),
        ),
        _ => return KeyVerdict::NotVerified,
    };
    match winhttp_request_inner("GET", host, path, &hdr, None, 6_000, false) {
        Ok((status_code, _)) => key_verdict_from_status(Some(status_code), false),
        Err(_) => KeyVerdict::Unreachable,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProbeResult {
    pub best_model: String,
    pub available_models: Vec<String>,
    pub note: String,
}

pub fn rank_gemini_model(id: &str) -> u32 {
    let low = id.trim().to_ascii_lowercase();
    let matches_family = |prefix: &str| -> bool {
        low == prefix
            || low.starts_with(&format!("{prefix}-preview"))
            || low.starts_with(&format!("{prefix}-exp"))
            || low.starts_with(&format!("{prefix}-0"))
            || low.starts_with(&format!("{prefix}-latest"))
    };
    if low.starts_with("gemini-4-neon") {
        return 1000;
    }
    if low.starts_with("gemini-4-hydrogen") {
        return 990;
    }
    if low.starts_with("gemini-4-argon") {
        return 980;
    }
    if low.starts_with("gemini-4-carbon") {
        return 970;
    }
    if low.starts_with("gemini-4-") {
        return 950;
    }
    if matches_family("gemini-3.8-pro") {
        return 890;
    }
    if matches_family("gemini-3.8-flash") {
        return 880;
    }
    if matches_family("gemini-3.5-pro") {
        return 870;
    }
    if low.starts_with("gemini-3.5-flash-lite") {
        return 770;
    }
    if matches_family("gemini-3.5-flash") {
        return 860;
    }
    if matches_family("gemini-3.1-pro") {
        return 850;
    }
    if low == "gemini-3-flash-preview" || low.starts_with("gemini-3-flash-preview") {
        return 790;
    }
    if low.starts_with("gemini-3.1-flash-lite") {
        return 760;
    }
    if matches_family("gemini-3-flash") {
        return 780;
    }
    if matches_family("gemini-2.5-pro") {
        return 750;
    }
    if low.starts_with("gemini-2.5-flash-lite") {
        return 640;
    }
    if matches_family("gemini-2.5-flash") {
        return 740;
    }
    if low.starts_with("gemini-3") {
        return 680;
    }
    if low.starts_with("gemini-2.5") {
        return 600;
    }
    if low.starts_with("gemini-") {
        return 400;
    }
    100
}

fn is_non_chat_gemini_model(id: &str) -> bool {
    let low = id.to_ascii_lowercase();
    [
        "-tts",
        "-image",
        "embedding",
        "imagen",
        "veo",
        "lyria",
        "aqa",
        "gemma-",
        "-transcribe",
        "-1.5",
        "-2.0",
    ]
    .iter()
    .any(|bad| low.contains(bad))
}

pub fn parse_gemini_models_json(raw: &str) -> Result<Vec<String>, String> {
    let root: Value = serde_json::from_str(raw).map_err(|e| format!("invalid Gemini JSON: {e}"))?;
    let arr = root
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing models array in Gemini response".to_string())?;
    let mut models = Vec::new();
    for item in arr {
        let supports_generate = item
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            .is_some_and(|methods| methods.iter().any(|m| m.as_str() == Some("generateContent")));
        if !supports_generate {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = name.strip_prefix("models/").unwrap_or(name).trim();
        if id.is_empty() || is_non_chat_gemini_model(id) {
            continue;
        }
        if !models.iter().any(|existing: &String| existing == id) {
            models.push(id.to_string());
        }
    }
    models.sort_by(|a, b| rank_gemini_model(b).cmp(&rank_gemini_model(a)).then_with(|| a.cmp(b)));
    Ok(models)
}

fn parse_data_id_models_json(
    raw: &str,
    provider_label: &str,
    allow: impl Fn(&str) -> bool,
    rank: impl Fn(&str) -> u32,
    limit: Option<usize>,
) -> Result<Vec<String>, String> {
    let root: Value = serde_json::from_str(raw).map_err(|e| format!("invalid {provider_label} JSON: {e}"))?;
    let arr = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing data array in {provider_label} response"))?;
    let mut models = Vec::new();
    for item in arr {
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if id.is_empty() || !allow(id) {
            continue;
        }
        if !models.iter().any(|e: &String| e == id) {
            models.push(id.to_string());
        }
    }
    models.sort_by(|a, b| rank(b).cmp(&rank(a)).then_with(|| a.cmp(b)));
    if let Some(max) = limit {
        models.truncate(max);
    }
    Ok(models)
}

fn rank_openai_model(id: &str) -> u32 {
    let low = id.to_ascii_lowercase();
    if low.starts_with("gpt-6") {
        900
    } else if low.starts_with("gpt-5") {
        800
    } else if low.starts_with("gpt-4.1") {
        700
    } else if low.starts_with("gpt-4o") {
        600
    } else if low.starts_with("o4") {
        500
    } else if low.starts_with("o3") {
        400
    } else if low.starts_with("gpt-") || low.starts_with("o1") {
        250
    } else {
        100
    }
}

pub fn parse_openai_models_json(raw: &str) -> Result<Vec<String>, String> {
    parse_data_id_models_json(
        raw,
        "OpenAI",
        |id| {
            let low = id.to_ascii_lowercase();
            ![
                "whisper",
                "tts",
                "dall-e",
                "embedding",
                "moderation",
                "audio",
                "realtime",
                "transcribe",
            ]
            .iter()
            .any(|bad| low.contains(bad))
        },
        rank_openai_model,
        Some(25),
    )
}

fn rank_anthropic_model(id: &str) -> u32 {
    let low = id.to_ascii_lowercase();
    if low.starts_with("claude-opus-4-6") || low.starts_with("claude-opus-4.6") {
        950
    } else if low.starts_with("claude-sonnet-4-6") || low.starts_with("claude-sonnet-4.6") {
        900
    } else if low.starts_with("claude-haiku-5") {
        850
    } else if low.contains("claude-4") || low.contains("claude-opus-4") || low.contains("claude-sonnet-4") {
        750
    } else if low.contains("claude-3") {
        650
    } else {
        100
    }
}

pub fn parse_anthropic_models_json(raw: &str) -> Result<Vec<String>, String> {
    parse_data_id_models_json(raw, "Anthropic", |_| true, rank_anthropic_model, Some(25))
}

fn rank_openrouter_model(id: &str) -> u32 {
    let low = id.to_ascii_lowercase();
    if low.starts_with("anthropic/claude-haiku-5.5") {
        1000
    } else if low.starts_with("anthropic/claude-sonnet") {
        900
    } else if low.starts_with("openai/gpt-5") {
        850
    } else if low.starts_with("google/gemini-4") {
        800
    } else if low.starts_with("google/gemini-3") {
        750
    } else if low.starts_with("openai/gpt-6") {
        720
    } else if low.starts_with("anthropic/claude-opus") {
        700
    } else if low.contains("vision") || low.contains("-vl") {
        300
    } else {
        100
    }
}

pub fn parse_openrouter_models_json(raw: &str) -> Result<Vec<String>, String> {
    let mut models = parse_data_id_models_json(raw, "OpenRouter", |_| true, rank_openrouter_model, Some(20))?;
    for pick in ["anthropic/claude-haiku-5.5", "openai/gpt-6-luna"] {
        if !models.iter().any(|m| m == pick) && models.len() < 22 {
            models.push(pick.to_string());
        }
    }
    Ok(models)
}

fn rank_deepseek_model(id: &str) -> u32 {
    let low = id.to_ascii_lowercase();
    if low == "deepseek-chat" {
        900
    } else if low == "deepseek-reasoner" {
        800
    } else if low == "deepseek-flash" {
        700
    } else {
        100
    }
}

pub fn parse_deepseek_models_json(raw: &str) -> Result<Vec<String>, String> {
    parse_data_id_models_json(raw, "DeepSeek", |_| true, rank_deepseek_model, None)
}

fn rank_nvidia_model(id: &str) -> u32 {
    let low = id.trim().to_ascii_lowercase();
    if low == "nvidia/nemotron-3.5-super-vl-120b-a12b" {
        100
    } else if low.contains("nemotron") && (low.contains("-vl-") || low.contains("omni")) && !low.contains("embed") {
        90
    } else if low.contains("vl") && !low.contains("embed") {
        80
    } else if low.contains("minimax-m3") || low.contains("kimi-k3") || low.contains("qwen4") {
        70
    } else if low.contains("nemotron-3.5-bolt") || low.contains("nemotron-3.5-lightning") {
        60
    } else if low.contains("embed") || low.contains("safety-guard") || low.contains("decision") {
        10
    } else {
        40
    }
}

pub fn parse_nvidia_models_json(raw: &str) -> Result<Vec<String>, String> {
    parse_data_id_models_json(
        raw,
        "NVIDIA",
        |id| {
            let low = id.to_ascii_lowercase();
            !low.contains("embed") && !low.contains("safety-guard") && !low.contains("decision")
        },
        rank_nvidia_model,
        Some(20),
    )
}

#[cfg(windows)]
fn winhttp_request_with_body(
    method: &str,
    host: &str,
    path: &str,
    headers: &str,
    body: Option<&[u8]>,
    timeout_ms: i32,
) -> Result<(u32, String), String> {
    winhttp_request_inner(method, host, path, headers, body, timeout_ms, true)
}

#[cfg(windows)]
fn winhttp_request_inner(
    method: &str,
    host: &str,
    path: &str,
    headers: &str,
    body: Option<&[u8]>,
    timeout_ms: i32,
    read_body: bool,
) -> Result<(u32, String), String> {
    use std::ffi::c_void;
    use windows::Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
        WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
        WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetTimeouts,
    };
    use windows::core::{Error as WinError, PCWSTR, w};

    let has_ctl = |s: &str| s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0);
    if method.is_empty() || has_ctl(method) {
        return Err("invalid HTTP method".into());
    }
    if host.is_empty() || has_ctl(host) {
        return Err("invalid HTTP host".into());
    }
    if path.is_empty() || has_ctl(path) {
        return Err("invalid HTTP path".into());
    }
    validate_http_headers(headers)?;

    struct H(*mut c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let t = bounded_winhttp_timeout_ms(timeout_ms);
    let resolve_t = t.min(5_000);
    let method_w: Vec<u16> = method.encode_utf16().chain(Some(0)).collect();
    let host_w: Vec<u16> = host.encode_utf16().chain(Some(0)).collect();
    let path_w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let hdr_w: Vec<u16> = headers.encode_utf16().chain(Some(0)).collect();

    unsafe {
        let sess = H(WinHttpOpen(
            w!("Voxis/0.3"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if sess.0.is_null() {
            return Err(format!("WinHttpOpen failed: {}", WinError::from_thread()));
        }
        WinHttpSetTimeouts(sess.0, resolve_t, t, t, t).map_err(|e| format!("WinHttpSetTimeouts(session): {e}"))?;
        let conn = H(WinHttpConnect(
            sess.0,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if conn.0.is_null() {
            return Err(format!("WinHttpConnect({host}) failed: {}", WinError::from_thread()));
        }
        let req = H(WinHttpOpenRequest(
            conn.0,
            PCWSTR(method_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null_mut(),
            WINHTTP_FLAG_SECURE,
        ));
        if req.0.is_null() {
            return Err(format!(
                "WinHttpOpenRequest({path}) failed: {}",
                WinError::from_thread()
            ));
        }
        WinHttpSetTimeouts(req.0, resolve_t, t, t, t).map_err(|e| format!("WinHttpSetTimeouts(request): {e}"))?;
        if hdr_w.len() > 1 {
            WinHttpAddRequestHeaders(
                req.0,
                &hdr_w[..hdr_w.len() - 1],
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| format!("WinHttpAddRequestHeaders: {e}"))?;
        }
        let (opt_ptr, len) = match body {
            Some(b) if !b.is_empty() => (Some(b.as_ptr().cast()), b.len() as u32),
            _ => (None, 0),
        };
        WinHttpSendRequest(req.0, None, opt_ptr, len, len, 0).map_err(|e| format!("WinHttpSendRequest: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| format!("WinHttpReceiveResponse: {e}"))?;

        let mut status_code = 0u32;
        let mut status_len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders: {e}"))?;

        if !read_body {
            return Ok((status_code, String::new()));
        }

        let mut raw_bytes = Vec::new();
        let mut buf = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut avail).map_err(|e| format!("WinHttpQueryDataAvailable: {e}"))?;
            if avail == 0 {
                break;
            }
            let cap = (avail as usize).min(65_536);
            buf.resize(cap, 0);
            let mut read = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), cap as u32, &mut read)
                .map_err(|e| format!("WinHttpReadData: {e}"))?;
            if read == 0 {
                break;
            }
            raw_bytes.extend_from_slice(&buf[..read as usize]);
            if raw_bytes.len() > 4 * 1024 * 1024 {
                break;
            }
        }
        Ok((status_code, String::from_utf8_lossy(&raw_bytes).into_owned()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GeminiProbeOutcome {
    Ok,
    InvalidOrQuota,
    TimedOutOrTransient,
}

const GEMINI_PROBE_MAX_CANDIDATES: usize = 3;

pub(super) fn pick_verified_gemini_model<F>(ranked: Vec<String>, mut probe: F) -> (String, Vec<String>, bool)
where
    F: FnMut(&str) -> GeminiProbeOutcome,
{
    let mut verified_best: Option<String> = None;
    let mut invalid_models = BTreeSet::new();
    let mut transient_failed = BTreeSet::new();

    for cand in ranked.iter().take(GEMINI_PROBE_MAX_CANDIDATES) {
        match probe(cand) {
            GeminiProbeOutcome::Ok => {
                verified_best = Some(cand.clone());
                break;
            }
            GeminiProbeOutcome::InvalidOrQuota => {
                invalid_models.insert(cand.clone());
            }
            GeminiProbeOutcome::TimedOutOrTransient => {
                transient_failed.insert(cand.clone());
            }
        }
    }

    let best_model = verified_best
        .clone()
        .or_else(|| {
            ranked
                .iter()
                .find(|m| !invalid_models.contains(*m) && !transient_failed.contains(*m))
                .cloned()
        })
        .or_else(|| ranked.iter().find(|m| !invalid_models.contains(*m)).cloned())
        .unwrap_or_else(|| "gemini-3-flash-preview".to_string());

    let mut available_models = vec![best_model.clone()];
    for m in ranked {
        if !invalid_models.contains(&m) && m != best_model {
            available_models.push(m);
        }
    }
    (best_model, available_models, verified_best.is_some())
}

#[cfg(windows)]
pub fn probe_provider_models_http(provider: &str, key: &str) -> Result<ModelProbeResult, String> {
    let info = provider_by_name(provider);
    if info.key_account.is_none() {
        return Ok(ModelProbeResult {
            best_model: info.default_model.to_string(),
            available_models: vec![info.default_model.to_string()],
            note: format!("Using {} default model: {}", info.name, info.default_model),
        });
    }
    if key.trim().is_empty() {
        return Err(format!("No API key saved for {}.", info.name));
    }
    let k = sanitize_api_key(key)?;

    match info.name {
        "Gemini" => {
            let hdr = format!("x-goog-api-key: {k}\r\n");
            let (status, body) = winhttp_request_with_body(
                "GET",
                "generativelanguage.googleapis.com",
                "/v1beta/models",
                &hdr,
                None,
                6000,
            )?;
            if !(200..300).contains(&status) {
                return Err(format!("Gemini /models returned HTTP {status}"));
            }
            let ranked = parse_gemini_models_json(&body)?;
            let total_listed = ranked.len();
            let ping_body = br#"{"contents":[{"parts":[{"text":"hi"}]}],"generationConfig":{"maxOutputTokens":16}}"#;
            let ping_hdr = format!("x-goog-api-key: {k}\r\nContent-Type: application/json\r\n");

            let (best_model, available_models, is_verified) = pick_verified_gemini_model(ranked, |cand| {
                let path = format!("/v1beta/models/{cand}:generateContent");
                match winhttp_request_with_body(
                    "POST",
                    "generativelanguage.googleapis.com",
                    &path,
                    &ping_hdr,
                    Some(ping_body),
                    2400,
                ) {
                    Ok((200, _)) => GeminiProbeOutcome::Ok,
                    Ok((400 | 403 | 404 | 429, _)) => GeminiProbeOutcome::InvalidOrQuota,
                    _ => GeminiProbeOutcome::TimedOutOrTransient,
                }
            });
            let note = if is_verified {
                format!("Verified best model on key: {best_model} ({total_listed} Gemini models listed)")
            } else {
                format!("Best listed Gemini model: {best_model} ({total_listed} Gemini models listed)")
            };
            Ok(ModelProbeResult {
                best_model,
                available_models,
                note,
            })
        }
        "OpenAI" => {
            let hdr = format!("Authorization: Bearer {k}\r\n");
            let (status, body) = winhttp_request_with_body("GET", "api.openai.com", "/v1/models", &hdr, None, 6000)?;
            if !(200..300).contains(&status) {
                return Err(format!("OpenAI /v1/models returned HTTP {status}"));
            }
            let available_models = parse_openai_models_json(&body)?;
            let best_model = available_models
                .first()
                .cloned()
                .unwrap_or_else(|| info.default_model.to_string());
            let note = format!(
                "Detected {} OpenAI models; selected {best_model}",
                available_models.len()
            );
            Ok(ModelProbeResult {
                best_model,
                available_models,
                note,
            })
        }
        "Anthropic" => {
            let hdr = format!("x-api-key: {k}\r\nanthropic-version: 2023-06-01\r\n");
            let (status, body) = winhttp_request_with_body("GET", "api.anthropic.com", "/v1/models", &hdr, None, 6000)?;
            if !(200..300).contains(&status) {
                return Err(format!("Anthropic /v1/models returned HTTP {status}"));
            }
            let available_models = parse_anthropic_models_json(&body)?;
            let best_model = available_models
                .first()
                .cloned()
                .unwrap_or_else(|| info.default_model.to_string());
            let note = format!(
                "Detected {} Anthropic models; selected {best_model}",
                available_models.len()
            );
            Ok(ModelProbeResult {
                best_model,
                available_models,
                note,
            })
        }
        "OpenRouter" => {
            let hdr = format!("Authorization: Bearer {k}\r\n");
            let (status, body) = winhttp_request_with_body("GET", "openrouter.ai", "/api/v1/models", &hdr, None, 6000)?;
            if !(200..300).contains(&status) {
                return Err(format!("OpenRouter /api/v1/models returned HTTP {status}"));
            }
            let available_models = parse_openrouter_models_json(&body)?;
            let best_model = available_models
                .first()
                .cloned()
                .unwrap_or_else(|| info.default_model.to_string());
            let note = format!(
                "Detected {} OpenRouter picks; selected {best_model}",
                available_models.len()
            );
            Ok(ModelProbeResult {
                best_model,
                available_models,
                note,
            })
        }
        "DeepSeek" => {
            let hdr = format!("Authorization: Bearer {k}\r\n");
            let (status, body) = winhttp_request_with_body("GET", "api.deepseek.com", "/models", &hdr, None, 6000)?;
            if !(200..300).contains(&status) {
                return Err(format!("DeepSeek /models returned HTTP {status}"));
            }
            let available_models = parse_deepseek_models_json(&body)?;
            let best_model = available_models
                .first()
                .cloned()
                .unwrap_or_else(|| info.default_model.to_string());
            let note = format!(
                "Detected {} DeepSeek models; selected {best_model}",
                available_models.len()
            );
            Ok(ModelProbeResult {
                best_model,
                available_models,
                note,
            })
        }
        "NVIDIA" => {
            let hdr = format!("Authorization: Bearer {k}\r\n");
            let (status, body) =
                winhttp_request_with_body("GET", "integrate.api.nvidia.com", "/v1/models", &hdr, None, 8000)?;
            if !(200..300).contains(&status) {
                return Err(format!("NVIDIA /v1/models returned HTTP {status}"));
            }
            let available_models = parse_nvidia_models_json(&body)?;
            let best_model = available_models
                .first()
                .cloned()
                .unwrap_or_else(|| info.default_model.to_string());
            let note = format!(
                "Detected {} NVIDIA models; selected {best_model}",
                available_models.len()
            );
            Ok(ModelProbeResult {
                best_model,
                available_models,
                note,
            })
        }
        other => Err(format!("Model probing is not supported for {other}")),
    }
}

#[cfg(not(windows))]
pub fn probe_provider_models_http(provider: &str, _key: &str) -> Result<ModelProbeResult, String> {
    let info = provider_by_name(provider);
    Ok(ModelProbeResult {
        best_model: info.default_model.to_string(),
        available_models: vec![info.default_model.to_string()],
        note: format!("Default model: {}", info.default_model),
    })
}
