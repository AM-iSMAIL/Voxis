//! Speech synthesis for Windows: SAPI5 COM (`ISpVoice`) async speak / stop /
//! voice enumeration, plus OpenAI streaming `gpt-4o-mini-tts` via `WinHttp`
//! with automatic SAPI5 fallback on error.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Win32::Media::Speech::{
    ISpObjectToken, ISpObjectTokenCategory, ISpVoice, SPCAT_VOICES, SPF_ASYNC, SPF_IS_NOT_XML,
    SPF_PURGEBEFORESPEAK, SPVOICESTATUS, SpObjectTokenCategory, SpVoice,
};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::core::{PCWSTR, w};

use serde_json::{Map, Value, json};

use super::creds;

const OPENAI_HOST: &str = "api.openai.com";
const OPENAI_TTS_PATH: &str = "/v1/audio/speech";
const OPENAI_TTS_MODEL: &str = "gpt-4o-mini-tts";
const DEFAULT_OPENAI_VOICE: &str = "coral";

pub type PcmSink = Arc<dyn Fn(&[u8]) + Send + Sync>;
pub type FlushSink = Arc<dyn Fn() + Send + Sync>;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn from_raw(raw: *mut c_void) -> Result<Self, String> {
        if raw.is_null() {
            Err(format!("winhttp: {}", windows::core::Error::from_thread()))
        } else {
            Ok(WinHttpHandle(raw))
        }
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: valid HINTERNET opened by WinHttp* and closed once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

enum SapiCmd {
    Speak {
        text: String,
        epoch: u64,
        purge: bool,
        voice_name: String,
        rate: i32,
    },
    Stop,
    ListVoices {
        reply: Sender<Result<Vec<String>, String>>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct SpeechPreferences {
    pub enabled: bool,
    pub use_openai: bool,
    pub voice_name: String,
    pub rate: f64,
}

impl Default for SpeechPreferences {
    fn default() -> Self {
        SpeechPreferences {
            enabled: true,
            use_openai: false,
            voice_name: String::new(),
            rate: 0.5,
        }
    }
}

pub struct WinSpeech {
    generation: Arc<AtomicU64>,
    sapi_tx: Arc<Mutex<Sender<SapiCmd>>>,
    sapi_thread: Option<JoinHandle<()>>,
    on_pcm: PcmSink,
    on_flush: FlushSink,
    openai_voice: Arc<Mutex<String>>,
    api_key_override: Arc<Mutex<Option<String>>>,
    prefs: Arc<Mutex<SpeechPreferences>>,
    last_spoken: Mutex<Option<(String, Instant)>>,
    tts_lock: Arc<Mutex<()>>,
    active_utterance: Arc<AtomicBool>,
}

impl Default for WinSpeech {
    fn default() -> Self {
        Self::new(Arc::new(|_| {}), Arc::new(|| {}))
    }
}

impl WinSpeech {
    pub fn new(on_pcm: PcmSink, on_flush: FlushSink) -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let active_utterance = Arc::new(AtomicBool::new(false));
        let (sapi_tx, sapi_rx) = channel::<SapiCmd>();
        let gen_ref = generation.clone();
        let active_ref = active_utterance.clone();
        let sapi_thread = std::thread::Builder::new()
            .name("voxis-sapi5".into())
            .spawn(move || run_sapi_thread(sapi_rx, gen_ref, active_ref))
            .ok();
        WinSpeech {
            generation,
            sapi_tx: Arc::new(Mutex::new(sapi_tx)),
            sapi_thread,
            on_pcm,
            on_flush,
            openai_voice: Arc::new(Mutex::new(DEFAULT_OPENAI_VOICE.to_string())),
            api_key_override: Arc::new(Mutex::new(None)),
            prefs: Arc::new(Mutex::new(SpeechPreferences::default())),
            last_spoken: Mutex::new(None),
            tts_lock: Arc::new(Mutex::new(())),
            active_utterance,
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.active_utterance.load(Ordering::SeqCst)
    }

    fn send_sapi(tx: &Mutex<Sender<SapiCmd>>, cmd: SapiCmd) -> bool {
        tx.lock().ok().and_then(|s| s.send(cmd).ok()).is_some()
    }

    pub fn set_preferences(&self, enabled: bool, use_openai: bool, voice_name: &str, rate: f64) {
        if let Ok(mut p) = self.prefs.lock() {
            p.enabled = enabled;
            p.use_openai = use_openai;
            p.voice_name = voice_name.trim().to_string();
            p.rate = rate.clamp(0.0, 1.0);
        }
        if use_openai && !voice_name.trim().is_empty() {
            self.set_openai_voice(voice_name);
        }
    }

    pub fn set_openai_voice(&self, voice: &str) {
        if let Ok(mut g) = self.openai_voice.lock()
            && !voice.trim().is_empty()
        {
            *g = voice.trim().to_string();
        }
    }

    pub fn set_openai_key(&self, key: Option<String>) {
        if let Ok(mut g) = self.api_key_override.lock() {
            *g = key.filter(|k| !k.trim().is_empty());
        }
    }

    fn resolve_openai_key(&self) -> Option<String> {
        if let Ok(g) = self.api_key_override.lock()
            && let Some(k) = g.as_ref()
            && !k.trim().is_empty()
        {
            return Some(k.clone());
        }
        if let Ok(k) = std::env::var("OPENAI_API_KEY")
            && !k.trim().is_empty()
        {
            return Some(k);
        }
        creds::get("OPENAI_API_KEY").ok().flatten().filter(|k| !k.trim().is_empty())
    }

    /// Enumerate installed SAPI5 voices on this Windows machine.
    pub fn list_voices(&self) -> Result<Vec<String>, String> {
        let (tx, rx) = channel();
        if !Self::send_sapi(&self.sapi_tx, SapiCmd::ListVoices { reply: tx }) {
            return Err("sapi5 worker unavailable".to_string());
        }
        rx.recv().map_err(|_| "sapi5 worker dropped reply".to_string())?
    }

    /// Speak `text` asynchronously, queuing behind in-flight speech unless `interrupt`
    /// is true (stops duplicate back-to-back sentences from chopping replies off).
    pub fn speak(&self, text: &str) {
        self.speak_with_interrupt(text, false, false);
    }

    /// Immediately purge current speech and speak `text` (used for manual test/preview).
    pub fn speak_immediate(&self, text: &str) {
        self.speak_with_interrupt(text, true, true);
    }

    fn speak_with_interrupt(&self, text: &str, interrupt: bool, ignore_disabled: bool) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let prefs = self
            .prefs
            .lock()
            .map(|p| p.clone())
            .unwrap_or_default();
        if !ignore_disabled && !prefs.enabled {
            return;
        }
        if !interrupt
            && let Ok(mut last) = self.last_spoken.lock()
        {
            let now = Instant::now();
            if let Some((prev, at)) = last.as_ref()
                && prev == trimmed
                && now.duration_since(*at).as_secs_f64() < 5.0
            {
                return;
            }
            *last = Some((trimmed.to_string(), now));
        }

        let sapi_rate = ((prefs.rate - 0.5) * 12.0).round().clamp(-6.0, 6.0) as i32;
        let openai_speed = (0.7 + prefs.rate * 0.6).clamp(0.7, 1.3);
        let allow_cloud = prefs.use_openai && std::env::var("VOXIS_NO_CLOUD_TTS").as_deref() != Ok("1");
        let cloud_key = allow_cloud.then(|| self.resolve_openai_key()).flatten();

        let epoch = if interrupt {
            let e = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            (self.on_flush)();
            if cloud_key.is_some() {
                let _ = Self::send_sapi(&self.sapi_tx, SapiCmd::Stop);
            }
            e
        } else {
            self.generation.load(Ordering::SeqCst).max(1)
        };

        let Some(api_key) = cloud_key else {
            self.active_utterance.store(true, Ordering::SeqCst);
            if !Self::send_sapi(
                &self.sapi_tx,
                SapiCmd::Speak {
                    text: trimmed.to_string(),
                    epoch,
                    purge: interrupt,
                    voice_name: prefs.voice_name,
                    rate: sapi_rate,
                },
            ) {
                self.active_utterance.store(false, Ordering::SeqCst);
            }
            return;
        };

        let voice = self
            .openai_voice
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_OPENAI_VOICE.to_string());
        let text_owned = trimmed.to_string();
        let voice_pref = prefs.voice_name.clone();
        let gen_ref = self.generation.clone();
        let sapi_tx = self.sapi_tx.clone();
        let on_pcm = self.on_pcm.clone();
        let tts_lock = self.tts_lock.clone();
        let active_ref = self.active_utterance.clone();
        active_ref.store(true, Ordering::SeqCst);
        if std::thread::Builder::new()
            .name("voxis-tts-http".into())
            .spawn(move || {
                let _guard = tts_lock.lock();
                if gen_ref.load(Ordering::SeqCst) != epoch {
                    active_ref.store(false, Ordering::SeqCst);
                    return;
                }
                if stream_openai_tts(&api_key, &voice, openai_speed, &text_owned, epoch, &gen_ref, &*on_pcm).is_err()
                    && gen_ref.load(Ordering::SeqCst) == epoch
                {
                    if !Self::send_sapi(
                        &sapi_tx,
                        SapiCmd::Speak {
                            text: text_owned,
                            epoch,
                            purge: interrupt,
                            voice_name: voice_pref,
                            rate: sapi_rate,
                        },
                    ) {
                        active_ref.store(false, Ordering::SeqCst);
                    }
                } else {
                    active_ref.store(false, Ordering::SeqCst);
                }
            })
            .is_err()
        {
            self.active_utterance.store(false, Ordering::SeqCst);
        }
    }

    /// Immediately stop any ongoing cloud TTS playback or SAPI5 utterance.
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.active_utterance.store(false, Ordering::SeqCst);
        if let Ok(mut last) = self.last_spoken.lock() {
            *last = None;
        }
        (self.on_flush)();
        let _ = Self::send_sapi(&self.sapi_tx, SapiCmd::Stop);
    }
}

impl Drop for WinSpeech {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let _ = Self::send_sapi(&self.sapi_tx, SapiCmd::Stop);
        let _ = Self::send_sapi(&self.sapi_tx, SapiCmd::Shutdown);
        if let Some(h) = self.sapi_thread.take() {
            let _ = h.join();
        }
    }
}

fn run_sapi_thread(
    rx: std::sync::mpsc::Receiver<SapiCmd>,
    generation: Arc<AtomicU64>,
    active_utterance: Arc<AtomicBool>,
) {
    // SAFETY: MTA COM apartment initialized for the lifetime of this worker thread.
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let voice: Option<ISpVoice> = unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_ALL) }.ok();

    let mut last_voice_name = String::new();
    let mut last_rate = i32::MIN;
    let mut sapi_busy = false;
    loop {
        let cmd = if sapi_busy {
            match rx.recv_timeout(std::time::Duration::from_millis(45)) {
                Ok(c) => c,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let still_speaking = voice.as_ref().is_some_and(|v| {
                        let mut st = SPVOICESTATUS::default();
                        unsafe { v.GetStatus(&mut st, std::ptr::null_mut()) }.is_ok()
                            && st.dwRunningState == 2
                    });
                    if !still_speaking {
                        sapi_busy = false;
                        active_utterance.store(false, Ordering::SeqCst);
                    }
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            }
        };
        match cmd {
            SapiCmd::Speak {
                text,
                epoch,
                purge,
                voice_name,
                rate,
            } => {
                if purge && generation.load(Ordering::SeqCst) != epoch {
                    sapi_busy = false;
                    active_utterance.store(false, Ordering::SeqCst);
                    continue;
                }
                if let Some(v) = &voice {
                    if voice_name != last_voice_name {
                        last_voice_name = voice_name.clone();
                        if voice_name.is_empty() {
                            let _ = unsafe { v.SetVoice(None) };
                        } else if let Some(tok) = unsafe { find_sapi_voice_token(&voice_name) } {
                            let _ = unsafe { v.SetVoice(&tok) };
                        }
                    }
                    if rate != last_rate {
                        last_rate = rate;
                        let _ = unsafe { v.SetRate(rate) };
                    }
                    let wide = to_wide(&text);
                    let mut flags = (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32;
                    if purge {
                        flags |= SPF_PURGEBEFORESPEAK.0 as u32;
                    }
                    // SAFETY: wide is null-terminated and lives across Speak().
                    let ok = unsafe { v.Speak(PCWSTR(wide.as_ptr()), flags, None) }.is_ok();
                    sapi_busy = ok;
                    active_utterance.store(ok, Ordering::SeqCst);
                } else {
                    sapi_busy = false;
                    active_utterance.store(false, Ordering::SeqCst);
                }
            }
            SapiCmd::Stop => {
                sapi_busy = false;
                active_utterance.store(false, Ordering::SeqCst);
                if let Some(v) = &voice {
                    let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_NOT_XML.0) as u32;
                    // SAFETY: empty wide string purges queued SAPI5 speech immediately.
                    let _ = unsafe { v.Speak(w!(""), flags, None) };
                }
            }
            SapiCmd::ListVoices { reply } => {
                let res = unsafe { enum_sapi_voices() };
                let _ = reply.send(res);
            }
            SapiCmd::Shutdown => break,
        }
    }

    drop(voice);
    if com_ok {
        // SAFETY: paired with successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() };
    }
}

unsafe fn find_sapi_voice_token(want: &str) -> Option<ISpObjectToken> {
    unsafe {
        let cat: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL).ok()?;
        cat.SetId(SPCAT_VOICES, false).ok()?;
        let tokens = cat.EnumTokens(PCWSTR::null(), PCWSTR::null()).ok()?;
        let mut count = 0u32;
        tokens.GetCount(&mut count).ok()?;
        for i in 0..count {
            if let Ok(tok) = tokens.Item(i) {
                let name = tok
                    .GetStringValue(PCWSTR::null())
                    .ok()
                    .and_then(|p| p.to_string().ok())
                    .unwrap_or_default();
                if name.eq_ignore_ascii_case(want) {
                    return Some(tok);
                }
            }
        }
    }
    None
}

unsafe fn enum_sapi_voices() -> Result<Vec<String>, String> {
    // SAFETY: COM SpObjectTokenCategory voice enumeration on an MTA thread.
    unsafe {
        let cat: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)
            .map_err(|e| format!("sapi5 SpObjectTokenCategory: {e}"))?;
        cat.SetId(SPCAT_VOICES, false)
            .map_err(|e| format!("sapi5 SetId: {e}"))?;
        let tokens = cat
            .EnumTokens(PCWSTR::null(), PCWSTR::null())
            .map_err(|e| format!("sapi5 EnumTokens: {e}"))?;
        let mut count = 0u32;
        tokens
            .GetCount(&mut count)
            .map_err(|e| format!("sapi5 GetCount: {e}"))?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(tok) = tokens.Item(i) {
                let name = tok
                    .GetStringValue(PCWSTR::null())
                    .ok()
                    .and_then(|p| p.to_string().ok())
                    .unwrap_or_default();
                if !name.is_empty() {
                    out.push(name);
                }
            }
        }
        Ok(out)
    }
}

fn stream_openai_tts(
    api_key: &str,
    voice: &str,
    speed: f64,
    text: &str,
    my_gen: u64,
    current_gen: &AtomicU64,
    on_pcm: &dyn Fn(&[u8]),
) -> Result<(), String> {
    let mut obj = Map::new();
    obj.insert("model".into(), json!(OPENAI_TTS_MODEL));
    obj.insert("voice".into(), json!(voice));
    obj.insert("input".into(), json!(text));
    obj.insert("response_format".into(), json!("pcm"));
    if (speed - 1.0).abs() > 0.02 {
        obj.insert("speed".into(), json!(speed));
    }
    let body = serde_json::to_string(&Value::Object(obj)).unwrap_or_default();
    let body_bytes = body.as_bytes();

    let clean_key = crate::ui::store::sanitize_api_key(api_key)?;
    let host_w = to_wide(OPENAI_HOST);
    let path_w = to_wide(OPENAI_TTS_PATH);
    let headers_w = to_wide(&format!(
        "Authorization: Bearer {clean_key}\r\nContent-Type: application/json\r\n"
    ));

    // SAFETY: WinHTTP handles are owned by WinHttpHandle RAII guards; buffers stay alive across calls.
    unsafe {
        let session = WinHttpHandle::from_raw(WinHttpOpen(
            w!("Voxis/0.3"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5_000, 5_000, 10_000, 15_000)
            .map_err(|e| format!("winhttp timeouts(session): {e}"))?;
        let connect = WinHttpHandle::from_raw(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ))?;
        let request = WinHttpHandle::from_raw(WinHttpOpenRequest(
            connect.0,
            w!("POST"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null_mut(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSetTimeouts(request.0, 5_000, 5_000, 10_000, 15_000)
            .map_err(|e| format!("winhttp timeouts(request): {e}"))?;
        WinHttpAddRequestHeaders(
            request.0,
            &headers_w[..headers_w.len() - 1],
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        )
        .map_err(|e| format!("winhttp headers: {e}"))?;
        WinHttpSendRequest(
            request.0,
            None,
            Some(body_bytes.as_ptr().cast()),
            body_bytes.len() as u32,
            body_bytes.len() as u32,
            0,
        )
        .map_err(|e| format!("winhttp send: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("winhttp response: {e}"))?;

        let mut status_code = 0u32;
        let mut status_len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("winhttp status: {e}"))?;
        if status_code != 200 {
            return Err(format!("openai tts HTTP {status_code}"));
        }

        let mut streamed_any = false;
        let mut odd: Option<u8> = None;
        let mut buf = Vec::<u8>::new();
        loop {
            if current_gen.load(Ordering::SeqCst) != my_gen {
                return Ok(());
            }
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail).map_err(|e| format!("winhttp available: {e}"))?;
            if avail == 0 {
                break;
            }
            let chunk_cap = (avail as usize).min(65_536);
            buf.resize(chunk_cap, 0);
            let mut read = 0u32;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), chunk_cap as u32, &mut read)
                .map_err(|e| format!("winhttp read: {e}"))?;
            if read == 0 {
                break;
            }
            if current_gen.load(Ordering::SeqCst) != my_gen {
                return Ok(());
            }
            let slice = &buf[..read as usize];
            if let Some(carry) = odd.take() {
                let mut aligned = Vec::with_capacity(1 + slice.len());
                aligned.push(carry);
                aligned.extend_from_slice(slice);
                if aligned.len() % 2 == 1 {
                    odd = aligned.pop();
                }
                if !aligned.is_empty() {
                    streamed_any = true;
                    on_pcm(&aligned);
                }
            } else {
                let even_len = slice.len() & !1;
                if slice.len() % 2 == 1 {
                    odd = Some(slice[even_len]);
                }
                if even_len > 0 {
                    streamed_any = true;
                    on_pcm(&slice[..even_len]);
                }
            }
        }
        if !streamed_any {
            return Err("openai tts returned empty PCM stream".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sapi5_lists_voices_and_handles_stop() {
        let speech = WinSpeech::default();
        // Should enumerate voices (or cleanly report unavailable on stripped Server Core).
        let _ = speech.list_voices();
        speech.stop();
    }

    #[test]
    fn preferences_and_dedupe_do_not_panic() {
        let speech = WinSpeech::default();
        speech.set_preferences(false, false, "", 0.75);
        speech.speak("ignored while disabled");
        speech.set_preferences(true, false, "", 0.6);
        speech.stop();
    }
}
