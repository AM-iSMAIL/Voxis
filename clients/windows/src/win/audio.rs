//! Windows WASAPI shared-mode microphone capture (resampled to 24 kHz mono
//! PCM16 in 40 ms / 1920-byte chunks) and voice output rendering, integrated
//! with [`WinSpeech`] (OpenAI streaming TTS + SAPI5 fallback).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxis_client_core::backend::AudioBackend;
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE,
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole, eRender,
};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::core::GUID;

const WAVE_FORMAT_IEEE_FLOAT_TAG: u32 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE_TAG: u32 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_PCM_GUID: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

use super::speech::WinSpeech;
use crate::audio_pcm::{
    self, MicStallWatchdog, PcmChunker, PcmFormat, StallStatus, TARGET_SAMPLE_RATE,
};

const MAX_CAPTURE_CHUNKS: usize = 250; // ~10s at 40ms/chunk
const MAX_RENDER_BYTES: usize = (TARGET_SAMPLE_RATE as usize) * 2 * 30; // 30s at 24kHz mono i16

struct OwnedHandle(HANDLE);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: valid handle owned exclusively by this guard.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct ComScope(bool);

impl ComScope {
    fn enter_mta() -> Self {
        // SAFETY: initializes COM on the current thread for its lifetime.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComScope(hr.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: paired with successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

unsafe fn parse_wave_format(pwfx: *const WAVEFORMATEX) -> Result<PcmFormat, String> {
    if pwfx.is_null() {
        return Err("wasapi: null mix format".into());
    }
    // SAFETY: WAVEFORMATEX is #[repr(C, packed(1))]; use unaligned reads.
    let wfx = unsafe { std::ptr::read_unaligned(pwfx) };
    let sample_rate = wfx.nSamplesPerSec;
    let channels = wfx.nChannels;
    let bits_per_sample = wfx.wBitsPerSample;
    let tag = wfx.wFormatTag as u32;

    let is_float = if tag == WAVE_FORMAT_IEEE_FLOAT_TAG {
        true
    } else if tag == WAVE_FORMAT_PCM {
        false
    } else if tag == WAVE_FORMAT_EXTENSIBLE_TAG && wfx.cbSize >= 22 {
        // SAFETY: cbSize >= 22 confirms pwfx points to WAVEFORMATEXTENSIBLE.
        let ext = unsafe { std::ptr::read_unaligned(pwfx.cast::<WAVEFORMATEXTENSIBLE>()) };
        let sub: GUID = ext.SubFormat;
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            true
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM_GUID {
            false
        } else {
            return Err("wasapi: unsupported extensible audio subformat".into());
        }
    } else {
        return Err(format!("wasapi: unsupported wave format tag {tag}"));
    };

    Ok(PcmFormat {
        sample_rate,
        channels,
        is_float,
        bits_per_sample,
    })
}

/// Enumerate active Windows audio capture (microphone) friendly names.
pub fn list_capture_devices() -> Vec<String> {
    let _com = ComScope::enter_mta();
    // SAFETY: read-only MMDeviceEnumerator endpoint property inspection.
    unsafe {
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return Vec::new();
        };
        let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let count = collection.GetCount().unwrap_or(0);
        let mut names = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = collection.Item(i) else { continue };
            let Ok(store) = dev.OpenPropertyStore(STGM_READ) else {
                continue;
            };
            let Ok(mut prop) = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) else {
                continue;
            };
            let name = prop
                .Anonymous
                .Anonymous
                .Anonymous
                .pwszVal
                .to_string()
                .unwrap_or_default();
            let _ = PropVariantClear(&mut prop);
            if !name.trim().is_empty() {
                names.push(name.trim().to_string());
            }
        }
        names
    }
}

pub fn has_capture_device() -> bool {
    !list_capture_devices().is_empty()
}

struct CaptureShared {
    chunks: Mutex<VecDeque<Vec<u8>>>,
    stop: AtomicBool,
    level_bits: AtomicU32,
    shared_level_bits: Option<Arc<AtomicU32>>,
    stall: Mutex<StallStatus>,
    event: Mutex<Option<OwnedHandle>>,
}

impl CaptureShared {
    fn new(shared_level_bits: Option<Arc<AtomicU32>>) -> Self {
        CaptureShared {
            chunks: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
            level_bits: AtomicU32::new(0.0f32.to_bits()),
            shared_level_bits,
            stall: Mutex::new(StallStatus::Healthy),
            event: Mutex::new(None),
        }
    }

    fn signal_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(g) = self.event.lock()
            && let Some(ev) = g.as_ref()
        {
            // SAFETY: valid event handle.
            unsafe {
                let _ = SetEvent(ev.0);
            }
        }
    }
}

fn run_capture_thread(shared: Arc<CaptureShared>, ready_tx: std::sync::mpsc::Sender<Result<(), String>>) {
    let _com = ComScope::enter_mta();
    let init = unsafe { init_wasapi_capture(&shared) };
    let (audio_client, capture_client, fmt, event_handle) = match init {
        Ok(tuple) => {
            if let Ok(mut g) = shared.event.lock() {
                *g = Some(OwnedHandle(tuple.3));
            }
            let _ = ready_tx.send(Ok(()));
            tuple
        }
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let started = Instant::now();
    let mut watchdog = MicStallWatchdog::default();
    watchdog.start(0.0);
    let mut chunker = PcmChunker::default();
    let mut phase = 0.0f64;
    let align = fmt.block_align();

    while !shared.stop.load(Ordering::SeqCst) {
        // SAFETY: event_handle belongs to shared.event and stays alive until shared drops.
        unsafe {
            WaitForSingleObject(event_handle, 50);
        }
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let now_s = started.elapsed().as_secs_f64();
        let mut got_packet = false;
        loop {
            let next_frames = unsafe { capture_client.GetNextPacketSize() }.unwrap_or(0);
            if next_frames == 0 {
                break;
            }
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            let res = unsafe {
                capture_client.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
            };
            if res.is_err() {
                break;
            }
            if num_frames > 0 && align > 0 {
                got_packet = true;
                let byte_len = num_frames as usize * align;
                let samples = if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                    let silence = vec![0u8; byte_len];
                    audio_pcm::resample_to_24k_mono(&silence, fmt, &mut phase)
                } else {
                    // SAFETY: GetBuffer guarantees byte_len readable bytes until ReleaseBuffer.
                    let slice = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                    audio_pcm::resample_to_24k_mono(slice, fmt, &mut phase)
                };
                if !samples.is_empty() {
                    let lvl = audio_pcm::rms_level(&samples) as f32;
                    shared.level_bits.store(lvl.to_bits(), Ordering::Relaxed);
                    if let Some(ext) = &shared.shared_level_bits {
                        ext.store(lvl.to_bits(), Ordering::Relaxed);
                    }
                    let emitted = chunker.push_samples(&samples);
                    if !emitted.is_empty()
                        && let Ok(mut q) = shared.chunks.lock()
                    {
                        for chunk in emitted {
                            if q.len() >= MAX_CAPTURE_CHUNKS {
                                q.pop_front();
                            }
                            q.push_back(chunk);
                        }
                    }
                }
            }
            unsafe {
                let _ = capture_client.ReleaseBuffer(num_frames);
            }
        }
        let status = if got_packet {
            watchdog.on_pcm(now_s).unwrap_or(StallStatus::Healthy)
        } else {
            watchdog.check(now_s)
        };
        if let Ok(mut st) = shared.stall.lock() {
            *st = status;
        }
    }

    if let Some(tail) = chunker.flush()
        && tail.len() >= 2
        && let Ok(mut q) = shared.chunks.lock()
    {
        let even = tail.len() & !1;
        if even > 0 {
            q.push_back(tail[..even].to_vec());
        }
    }
    unsafe {
        let _ = audio_client.Stop();
    }
    if let Ok(mut g) = shared.event.lock() {
        *g = None;
    }
}

unsafe fn init_wasapi_capture(
    _shared: &CaptureShared,
) -> Result<(IAudioClient, IAudioCaptureClient, PcmFormat, HANDLE), String> {
    // SAFETY: COM initialized on capture thread.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("microphone unavailable: enumerator: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .map_err(|e| format!("microphone unavailable: {e}"))?;
        let audio_client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("microphone unavailable: activate: {e}"))?;
        let pwfx = audio_client
            .GetMixFormat()
            .map_err(|e| format!("microphone unavailable: mix format: {e}"))?;
        let fmt_res = parse_wave_format(pwfx);
        let init_res = fmt_res.and_then(|fmt| {
            audio_client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    1_000_000, // 100 ms buffer in 100-ns units
                    0,
                    pwfx,
                    None,
                )
                .map_err(|e| format!("microphone unavailable: initialize: {e}"))?;
            Ok(fmt)
        });
        CoTaskMemFree(Some(pwfx.cast()));
        let fmt = init_res?;
        let ev = CreateEventW(None, false, false, None)
            .map_err(|e| format!("microphone unavailable: event: {e}"))?;
        if let Err(e) = audio_client.SetEventHandle(ev) {
            let _ = CloseHandle(ev);
            return Err(format!("microphone unavailable: event handle: {e}"));
        }
        let capture_client: IAudioCaptureClient = match audio_client.GetService() {
            Ok(c) => c,
            Err(e) => {
                let _ = CloseHandle(ev);
                return Err(format!("microphone unavailable: service: {e}"));
            }
        };
        if let Err(e) = audio_client.Start() {
            let _ = CloseHandle(ev);
            return Err(format!("microphone unavailable: start: {e}"));
        }
        Ok((audio_client, capture_client, fmt, ev))
    }
}

const PREBUFFER_BYTES: usize = (TARGET_SAMPLE_RATE as usize) * 2 * 60 / 1000; // 60ms jitter buffer
const PREBUFFER_MAX_WAIT: Duration = Duration::from_millis(50);
const ECHO_TAIL_MS: u64 = 420;
const MIC_NOISE_PEAK_THRESHOLD: i16 = 120;
const MIC_SPEECH_HOLD_MS: u64 = 650;

fn pcm16_peak(pcm: &[u8]) -> i16 {
    let mut peak: i32 = 0;
    for pair in pcm.chunks_exact(2) {
        let s = (i16::from_le_bytes([pair[0], pair[1]]) as i32).abs();
        if s > peak {
            peak = s;
        }
    }
    peak.min(i16::MAX as i32) as i16
}

/// Gate outgoing WASAPI mic PCM against two laptop-speaker problems:
/// 1) Acoustic feedback while Voxis's own voice renderer/SAPI is speaking (+ echo tail);
/// 2) Idle room hum/fan flutter when quiet after speech hangover expires.
fn gate_live_mic_pcm(pcm: &mut [u8], echo_active: bool, speech_hold_until: &mut Option<Instant>, now: Instant) -> bool {
    if pcm.is_empty() {
        return false;
    }
    if echo_active {
        pcm.fill(0);
        *speech_hold_until = None;
        return false;
    }
    if pcm16_peak(pcm) >= MIC_NOISE_PEAK_THRESHOLD {
        *speech_hold_until = Some(now + Duration::from_millis(MIC_SPEECH_HOLD_MS));
        return true;
    }
    if speech_hold_until.is_some_and(|until| now < until) {
        return true;
    }
    pcm.fill(0);
    *speech_hold_until = None;
    false
}

struct RenderShared {
    queue: Mutex<VecDeque<u8>>,
    wake: Condvar,
    flush_gen: AtomicU64,
    shutdown: AtomicBool,
    first_enqueue: Mutex<Option<Instant>>,
    last_output_at: Mutex<Option<Instant>>,
}

impl RenderShared {
    fn new() -> Self {
        RenderShared {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            flush_gen: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            first_enqueue: Mutex::new(None),
            last_output_at: Mutex::new(None),
        }
    }

    fn touch_output(&self) {
        if let Ok(mut g) = self.last_output_at.lock() {
            *g = Some(Instant::now());
        }
    }
}

pub struct VoiceRenderer {
    shared: Arc<RenderShared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct SharedAudioPipeline {
    renderer: Arc<VoiceRenderer>,
    pub speech: Arc<WinSpeech>,
    mic_level_bits: Arc<AtomicU32>,
}

impl SharedAudioPipeline {
    pub fn new() -> Self {
        let renderer = VoiceRenderer::new();
        let r_pcm = renderer.clone();
        let r_flush = renderer.clone();
        let speech = Arc::new(WinSpeech::new(
            Arc::new(move |pcm| r_pcm.push_pcm(pcm)),
            Arc::new(move || r_flush.flush()),
        ));
        Self {
            renderer,
            speech,
            mic_level_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
        }
    }

    pub fn mic_level_rms(&self) -> f32 {
        f32::from_bits(self.mic_level_bits.load(Ordering::Relaxed))
    }

    pub fn make_backend(&self) -> WinAudio {
        WinAudio::with_shared(
            self.renderer.clone(),
            self.speech.clone(),
            self.mic_level_bits.clone(),
        )
    }
}

impl Default for SharedAudioPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceRenderer {
    fn new() -> Arc<Self> {
        Arc::new(VoiceRenderer {
            shared: Arc::new(RenderShared::new()),
            thread: Mutex::new(None),
        })
    }

    fn ensure_started(&self) {
        let Ok(mut guard) = self.thread.lock() else {
            return;
        };
        if guard.is_some() {
            return;
        }
        let shared = self.shared.clone();
        if let Ok(handle) = std::thread::Builder::new()
            .name("voxis-wasapi-render".into())
            .spawn(move || run_render_thread(shared))
        {
            *guard = Some(handle);
        }
    }

    fn push_pcm(&self, pcm: &[u8]) {
        if pcm.len() < 2 {
            return;
        }
        let even = pcm.len() & !1;
        self.ensure_started();
        if let Ok(mut q) = self.shared.queue.lock() {
            if q.is_empty()
                && let Ok(mut first) = self.shared.first_enqueue.lock()
            {
                *first = Some(Instant::now());
            }
            let overflow = (q.len() + even).saturating_sub(MAX_RENDER_BYTES);
            for _ in 0..overflow {
                let _ = q.pop_front();
            }
            q.extend(&pcm[..even]);
            self.shared.touch_output();
            self.shared.wake.notify_all();
        }
    }

    fn is_echo_active(&self) -> bool {
        if let Ok(q) = self.shared.queue.lock()
            && !q.is_empty()
        {
            return true;
        }
        self.shared
            .last_output_at
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|t| t.elapsed() < Duration::from_millis(ECHO_TAIL_MS))
    }

    fn flush(&self) {
        self.shared.flush_gen.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut first) = self.shared.first_enqueue.lock() {
            *first = None;
        }
        if let Ok(mut last) = self.shared.last_output_at.lock() {
            *last = None;
        }
        if let Ok(mut q) = self.shared.queue.lock() {
            q.clear();
            self.shared.wake.notify_all();
        }
    }
}

impl Drop for VoiceRenderer {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        if let Ok(mut g) = self.thread.lock()
            && let Some(h) = g.take()
        {
            let _ = h.join();
        }
    }
}

fn run_render_thread(shared: Arc<RenderShared>) {
    let _com = ComScope::enter_mta();
    let Ok((audio_client, render_client, fmt, buf_frames)) = (unsafe { init_wasapi_render() }) else {
        return;
    };
    let mut last_flush = shared.flush_gen.load(Ordering::SeqCst);
    let mut phase = 0.0f64;
    let mut prev_sample = 0.0f64;
    let mut has_prev = false;
    let mut priming = true;
    let align = fmt.block_align();
    if align == 0 || fmt.sample_rate == 0 {
        return;
    }

    while !shared.shutdown.load(Ordering::SeqCst) {
        let cur_flush = shared.flush_gen.load(Ordering::SeqCst);
        if cur_flush != last_flush {
            last_flush = cur_flush;
            phase = 0.0;
            prev_sample = 0.0;
            has_prev = false;
            priming = true;
            unsafe {
                let _ = audio_client.Stop();
                let _ = audio_client.Reset();
                let _ = audio_client.Start();
            }
        }
        let chunk = {
            let Ok(mut q) = shared.queue.lock() else {
                break;
            };
            while q.is_empty() && !shared.shutdown.load(Ordering::SeqCst) {
                priming = true;
                has_prev = false;
                phase = 0.0;
                let (guard, _) = shared.wake.wait_timeout(q, Duration::from_millis(20)).unwrap();
                q = guard;
            }
            if shared.shutdown.load(Ordering::SeqCst) {
                break;
            }
            if priming {
                let elapsed = shared
                    .first_enqueue
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .map(|t| t.elapsed())
                    .unwrap_or(PREBUFFER_MAX_WAIT);
                if q.len() < PREBUFFER_BYTES && elapsed < PREBUFFER_MAX_WAIT {
                    let _ = shared.wake.wait_timeout(q, Duration::from_millis(8));
                    continue;
                }
                priming = false;
            }
            let padding = unsafe { audio_client.GetCurrentPadding() }.unwrap_or(buf_frames);
            let avail_out = buf_frames.saturating_sub(padding);
            if avail_out == 0 {
                drop(q);
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            // Pull proportional 24 kHz mono i16 bytes (2 bytes/sample) to fill available render frames.
            let needed_in_samples =
                ((avail_out as f64 * TARGET_SAMPLE_RATE as f64 / fmt.sample_rate as f64).ceil() as usize).max(1);
            let take_bytes = (needed_in_samples * 2).min(q.len() & !1);
            let mut raw = Vec::with_capacity(take_bytes);
            for _ in 0..take_bytes {
                if let Some(b) = q.pop_front() {
                    raw.push(b);
                }
            }
            raw
        };
        if chunk.is_empty() {
            continue;
        }
        let rendered = audio_pcm::resample_24k_mono_to_render_continuous(
            &chunk,
            fmt,
            &mut phase,
            &mut prev_sample,
            has_prev,
        );
        has_prev = true;
        let mut offset = 0usize;
        let total_frames = rendered.len() / align;
        while offset < total_frames && !shared.shutdown.load(Ordering::SeqCst) {
            if shared.flush_gen.load(Ordering::SeqCst) != last_flush {
                break;
            }
            let padding = unsafe { audio_client.GetCurrentPadding() }.unwrap_or(buf_frames);
            let avail = buf_frames.saturating_sub(padding) as usize;
            if avail == 0 {
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            let write_frames = avail.min(total_frames - offset);
            let ptr = unsafe { render_client.GetBuffer(write_frames as u32) };
            let Ok(ptr) = ptr else {
                break;
            };
            let bytes_to_copy = write_frames * align;
            let src_start = offset * align;
            // SAFETY: WASAPI GetBuffer grants exclusive write access to bytes_to_copy bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(rendered[src_start..].as_ptr(), ptr, bytes_to_copy);
                let _ = render_client.ReleaseBuffer(write_frames as u32, 0);
            }
            shared.touch_output();
            offset += write_frames;
        }
    }
    unsafe {
        let _ = audio_client.Stop();
    }
}

unsafe fn init_wasapi_render() -> Result<(IAudioClient, IAudioRenderClient, PcmFormat, u32), String> {
    // SAFETY: COM initialized on render thread.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("render: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("render device: {e}"))?;
        let audio_client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("render activate: {e}"))?;
        let pwfx = audio_client.GetMixFormat().map_err(|e| format!("render format: {e}"))?;
        let fmt_res = parse_wave_format(pwfx);
        let init_res = fmt_res.and_then(|fmt| {
            audio_client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, pwfx, None)
                .map_err(|e| format!("render init: {e}"))?;
            Ok(fmt)
        });
        CoTaskMemFree(Some(pwfx.cast()));
        let fmt = init_res?;
        let buf_frames = audio_client.GetBufferSize().map_err(|e| format!("render buf: {e}"))?;
        let render_client: IAudioRenderClient = audio_client
            .GetService()
            .map_err(|e| format!("render service: {e}"))?;
        audio_client.Start().map_err(|e| format!("render start: {e}"))?;
        Ok((audio_client, render_client, fmt, buf_frames))
    }
}

struct ActiveCapture {
    shared: Arc<CaptureShared>,
    thread: JoinHandle<()>,
}

pub struct WinAudio {
    capture: Option<ActiveCapture>,
    renderer: Arc<VoiceRenderer>,
    speech: Arc<WinSpeech>,
    shared_level_bits: Option<Arc<AtomicU32>>,
    mic_hold_until: Option<Instant>,
}

impl Default for WinAudio {
    fn default() -> Self {
        Self::new()
    }
}

impl WinAudio {
    pub fn new() -> Self {
        let renderer = VoiceRenderer::new();
        let r_pcm = renderer.clone();
        let r_flush = renderer.clone();
        let speech = Arc::new(WinSpeech::new(
            Arc::new(move |pcm| r_pcm.push_pcm(pcm)),
            Arc::new(move || r_flush.flush()),
        ));
        Self::with_speech(renderer, speech)
    }

    fn with_speech(renderer: Arc<VoiceRenderer>, speech: Arc<WinSpeech>) -> Self {
        WinAudio {
            capture: None,
            renderer,
            speech,
            shared_level_bits: None,
            mic_hold_until: None,
        }
    }

    fn with_shared(
        renderer: Arc<VoiceRenderer>,
        speech: Arc<WinSpeech>,
        shared_level_bits: Arc<AtomicU32>,
    ) -> Self {
        WinAudio {
            capture: None,
            renderer,
            speech,
            shared_level_bits: Some(shared_level_bits),
            mic_hold_until: None,
        }
    }

    pub fn mic_active(&self) -> bool {
        self.capture.is_some()
    }

    pub fn mic_level(&self) -> f64 {
        self.capture
            .as_ref()
            .map(|c| f32::from_bits(c.shared.level_bits.load(Ordering::Relaxed)) as f64)
            .unwrap_or(0.0)
    }

    pub fn stall_status(&self) -> StallStatus {
        self.capture
            .as_ref()
            .and_then(|c| c.shared.stall.lock().ok().map(|g| *g))
            .unwrap_or(StallStatus::Healthy)
    }

    pub fn speech(&self) -> &WinSpeech {
        &self.speech
    }
}

impl Drop for WinAudio {
    fn drop(&mut self) {
        self.stop_mic();
    }
}

impl AudioBackend for WinAudio {
    fn start_mic(&mut self) -> Result<(), String> {
        if self.capture.is_some() {
            return Ok(());
        }
        let shared = Arc::new(CaptureShared::new(self.shared_level_bits.clone()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let s_clone = shared.clone();
        let thread = std::thread::Builder::new()
            .name("voxis-wasapi-capture".into())
            .spawn(move || run_capture_thread(s_clone, ready_tx))
            .map_err(|e| format!("microphone unavailable: thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                self.capture = Some(ActiveCapture { shared, thread });
                Ok(())
            }
            Ok(Err(e)) => {
                shared.signal_stop();
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                shared.signal_stop();
                let _ = thread.join();
                Err("microphone unavailable: WASAPI capture thread timed out".into())
            }
        }
    }

    fn drain_mic_pcm(&mut self) -> Vec<u8> {
        let Some(active) = &self.capture else {
            return Vec::new();
        };
        let Ok(mut q) = active.shared.chunks.lock() else {
            return Vec::new();
        };
        let total: usize = q.iter().map(Vec::len).sum();
        let mut out = Vec::with_capacity(total);
        while let Some(chunk) = q.pop_front() {
            out.extend_from_slice(&chunk);
        }
        let echo_active = self.renderer.is_echo_active() || self.speech.is_speaking();
        if !gate_live_mic_pcm(&mut out, echo_active, &mut self.mic_hold_until, Instant::now()) {
            active.shared.level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
            if let Some(ext) = &active.shared.shared_level_bits {
                ext.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
        }
        out
    }

    fn stop_mic(&mut self) {
        if let Some(active) = self.capture.take() {
            if let Some(ext) = &active.shared.shared_level_bits {
                ext.store(0.0f32.to_bits(), Ordering::Relaxed);
            }
            active.shared.signal_stop();
            let _ = active.thread.join();
        }
    }

    fn play_voice_pcm(&mut self, pcm: &[u8]) {
        self.renderer.push_pcm(pcm);
    }

    fn flush_voice(&mut self) {
        self.renderer.flush();
    }

    fn speak_text(&mut self, text: &str) {
        self.speech.speak(text);
    }

    fn stop_speaking(&mut self) {
        self.speech.stop();
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec!["voice.out".to_string()];
        if self.mic_active() || has_capture_device() {
            caps.push("live".to_string());
        }
        caps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_capture_devices_without_panicking() {
        let _devices = list_capture_devices();
        let mut audio = WinAudio::new();
        assert!(audio.capabilities().contains(&"voice.out".to_string()));
        audio.stop_mic();
        audio.flush_voice();
    }

    #[test]
    fn mic_gate_suppresses_speaker_echo_and_quiet_hum_while_keeping_speech_tail() {
        let mut hold = None;
        let t0 = Instant::now();
        // Low ambient noise (peak 40 < 120) is zeroed when idle.
        let mut quiet = [40i16, -35].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        assert!(!gate_live_mic_pcm(&mut quiet, false, &mut hold, t0));
        assert!(quiet.iter().all(|&b| b == 0));

        // Real speech passes and opens the 650 ms holdover tail.
        let mut speech = [900i16, -800].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        assert!(gate_live_mic_pcm(&mut speech, false, &mut hold, t0 + Duration::from_millis(50)));
        assert_ne!(speech, vec![0; 4]);

        // Brief pause (< 650 ms) passes cleanly so end-of-speech VAD triggers.
        let mut tail = [20i16, -15].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        assert!(gate_live_mic_pcm(&mut tail, false, &mut hold, t0 + Duration::from_millis(200)));

        // Speaker echo ALWAYS zeroes and clears holdover.
        let mut loud_echo = [8000i16, -8000].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        assert!(!gate_live_mic_pcm(&mut loud_echo, true, &mut hold, t0 + Duration::from_millis(250)));
        assert!(loud_echo.iter().all(|&b| b == 0));
        assert!(hold.is_none());
    }
}
