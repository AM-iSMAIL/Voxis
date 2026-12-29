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
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eCommunications, eConsole, eRender,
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

type CaptureStream = (IAudioClient, IAudioCaptureClient, PcmFormat, HANDLE, String);

fn run_capture_thread(shared: Arc<CaptureShared>, ready_tx: std::sync::mpsc::Sender<Result<(), String>>) {
    let _com = ComScope::enter_mta();
    unsafe {
        let mut init = init_wasapi_capture(&shared);
        let (mut audio_client, mut capture_client, mut fmt, mut event_handle, mut active_id) = match init.take() {
            Some(Ok(tuple)) => {
                if let Ok(mut g) = shared.event.lock() {
                    *g = Some(OwnedHandle(tuple.3));
                }
                let _ = ready_tx.send(Ok(()));
                tuple
            }
            Some(Err(e)) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
            None => return,
        };

        let started = Instant::now();
        let mut watchdog = MicStallWatchdog::default();
        watchdog.start(0.0);
        let mut chunker = PcmChunker::default();
        let mut phase = 0.0f64;
        let mut last_dev_check = Instant::now();
        let mut align = fmt.block_align();

        while !shared.stop.load(Ordering::SeqCst) {
            WaitForSingleObject(event_handle, 50);
            if shared.stop.load(Ordering::SeqCst) {
                break;
            }
            let now_s = started.elapsed().as_secs_f64();
            let mut got_packet = false;
            let mut device_lost = false;
            loop {
                let next_frames = match capture_client.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(_) => {
                        device_lost = true;
                        break;
                    }
                };
                if next_frames == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                let res = capture_client.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None);
                if res.is_err() {
                    device_lost = true;
                    break;
                }
                if num_frames > 0 && align > 0 {
                    got_packet = true;
                    let byte_len = num_frames as usize * align;
                    let samples = if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                        let silence = vec![0u8; byte_len];
                        audio_pcm::resample_to_24k_mono(&silence, fmt, &mut phase)
                    } else {
                        let slice = std::slice::from_raw_parts(data_ptr, byte_len);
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
                if capture_client.ReleaseBuffer(num_frames).is_err() {
                    device_lost = true;
                    break;
                }
            }

            // Re-open capture automatically if the headset connects/disconnects or invalidates the stream.
            if !device_lost && last_dev_check.elapsed() >= Duration::from_millis(1200) {
                last_dev_check = Instant::now();
                if let Some(cur_id) = default_endpoint_id(eCapture)
                    && cur_id != active_id
                {
                    eprintln!("wasapi capture default changed; switching to new endpoint");
                    device_lost = true;
                }
            }
            if device_lost {
                let _ = audio_client.Stop();
                if let Ok(mut g) = shared.event.lock() {
                    *g = None;
                }
                std::thread::sleep(Duration::from_millis(150));
                if let Some(Ok(tuple)) = init_wasapi_capture(&shared) {
                    audio_client = tuple.0;
                    capture_client = tuple.1;
                    fmt = tuple.2;
                    event_handle = tuple.3;
                    active_id = tuple.4;
                    align = fmt.block_align();
                    phase = 0.0;
                    if let Ok(mut g) = shared.event.lock() {
                        *g = Some(OwnedHandle(event_handle));
                    }
                    last_dev_check = Instant::now();
                } else {
                    break;
                }
                continue;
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
        let _ = audio_client.Stop();
        if let Ok(mut g) = shared.event.lock() {
            *g = None;
        }
    }
}

unsafe fn get_preferred_endpoint(enumerator: &IMMDeviceEnumerator, flow: windows::Win32::Media::Audio::EDataFlow) -> Result<(IMMDevice, String), String> {
    // Prefer eCommunications so Bluetooth/USB headsets route voice in & out automatically;
    // falls back to eConsole when no separate communications headset is active.
    let device = unsafe {
        enumerator
            .GetDefaultAudioEndpoint(flow, eCommunications)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(flow, eConsole))
    }
    .map_err(|e| format!("audio endpoint unavailable: {e}"))?;
    let id = unsafe { device.GetId() }
        .ok()
        .and_then(|p| {
            let s = unsafe { p.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(p.0.cast())) };
            s
        })
        .unwrap_or_default();
    Ok((device, id))
}

unsafe fn default_endpoint_id(flow: windows::Win32::Media::Audio::EDataFlow) -> Option<String> {
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    unsafe { get_preferred_endpoint(&enumerator, flow) }.ok().map(|(_, id)| id)
}

unsafe fn init_wasapi_capture(_shared: &CaptureShared) -> Option<Result<CaptureStream, String>> {
    Some((|| unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("microphone unavailable: enumerator: {e}"))?;
        let (device, id) = get_preferred_endpoint(&enumerator, eCapture)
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
        Ok((audio_client, capture_client, fmt, ev, id))
    })())
}

const PREBUFFER_BYTES: usize = (TARGET_SAMPLE_RATE as usize) * 2 * 40 / 1000; // 40ms jitter buffer
const PREBUFFER_MAX_WAIT: Duration = Duration::from_millis(30);
const ECHO_TAIL_MS: u64 = 240;
const MIC_OPEN_PEAK_THRESHOLD: i16 = 85;
const MIC_OPEN_RMS_THRESHOLD: i32 = 48;
const MIC_SPEECH_HOLD_MS: u64 = 850;
const MIC_PREROLL_CHUNKS: usize = 5; // 5 x 40ms = 200ms pre-roll preserves soft word onsets

fn pcm16_peak_and_rms(pcm: &[u8]) -> (i16, i32) {
    let mut peak: i32 = 0;
    let mut sum_sq: u64 = 0;
    let mut count: u64 = 0;
    for pair in pcm.chunks_exact(2) {
        let s = i16::from_le_bytes([pair[0], pair[1]]) as i32;
        let a = s.abs();
        if a > peak {
            peak = a;
        }
        sum_sq += (a as u64) * (a as u64);
        count += 1;
    }
    let rms = sum_sq
        .checked_div(count)
        .map_or(0, |mean| (mean as f64).sqrt() as i32);
    (peak.min(i16::MAX as i32) as i16, rms)
}

/// Gate outgoing WASAPI mic PCM against two laptop-speaker problems while
/// preserving soft leading consonants ("c", "s", "f", "p", "t") via a 200 ms
/// pre-roll ring buffer:
/// 1) Acoustic feedback while Voxis's own voice renderer/SAPI is speaking (+ echo tail);
/// 2) Steady idle room hum/fan flutter when quiet after speech hangover expires.
#[derive(Default)]
struct MicGate {
    hold_until: Option<Instant>,
    preroll: VecDeque<Vec<u8>>,
}

impl MicGate {
    fn process_chunks(&mut self, chunks: Vec<Vec<u8>>, echo_active: bool, now: Instant) -> (Vec<u8>, bool) {
        if chunks.is_empty() {
            return (Vec::new(), false);
        }
        let mut out = Vec::with_capacity(chunks.iter().map(Vec::len).sum());
        let mut any_open = false;
        for chunk in chunks {
            if chunk.is_empty() {
                continue;
            }
            if echo_active {
                self.hold_until = None;
                self.preroll.clear();
                out.extend(std::iter::repeat_n(0u8, chunk.len()));
                continue;
            }
            let (peak, rms) = pcm16_peak_and_rms(&chunk);
            let voiced = peak >= MIC_OPEN_PEAK_THRESHOLD || rms >= MIC_OPEN_RMS_THRESHOLD;
            if voiced {
                if self.hold_until.is_none() {
                    // Flush 200 ms pre-roll right ahead of the trigger chunk so word starts are never clipped.
                    while let Some(pre) = self.preroll.pop_front() {
                        out.extend_from_slice(&pre);
                    }
                }
                self.hold_until = Some(now + Duration::from_millis(MIC_SPEECH_HOLD_MS));
                out.extend_from_slice(&chunk);
                any_open = true;
            } else if self.hold_until.is_some_and(|until| now < until) {
                out.extend_from_slice(&chunk);
                any_open = true;
            } else {
                self.hold_until = None;
                while self.preroll.len() >= MIC_PREROLL_CHUNKS {
                    self.preroll.pop_front();
                }
                self.preroll.push_back(chunk.clone());
                out.extend(std::iter::repeat_n(0u8, chunk.len()));
            }
        }
        (out, any_open)
    }
}

struct RenderShared {
    queue: Mutex<VecDeque<u8>>,
    wake: Condvar,
    flush_gen: AtomicU64,
    shutdown: AtomicBool,
    render_alive: AtomicBool,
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
            render_alive: AtomicBool::new(false),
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
        if let Some(h) = guard.take() {
            if !h.is_finished() {
                *guard = Some(h);
                return;
            }
            let _ = h.join();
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
        if !self.shared.render_alive.load(Ordering::Relaxed) {
            return false;
        }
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
    let mut last_dev_check = Instant::now();
    let mut device_state = unsafe { init_wasapi_render() }.ok();
    if let Some((_, _, fmt, _, _)) = &device_state
        && (fmt.block_align() == 0 || fmt.sample_rate == 0)
    {
        device_state = None;
    }
    if device_state.is_none() {
        eprintln!("wasapi render init failed; will retry on next audio chunk");
    }
    shared.render_alive.store(device_state.is_some(), Ordering::Relaxed);
    let mut last_flush = shared.flush_gen.load(Ordering::SeqCst);
    let mut phase = 0.0f64;
    let mut prev_sample = 0.0f64;
    let mut has_prev = false;
    let mut priming = true;

    while !shared.shutdown.load(Ordering::SeqCst) {
        if device_state.is_none() {
            match unsafe { init_wasapi_render() } {
                Ok(dev) if dev.2.block_align() > 0 && dev.2.sample_rate > 0 => {
                    device_state = Some(dev);
                    last_dev_check = Instant::now();
                    phase = 0.0;
                    prev_sample = 0.0;
                    has_prev = false;
                    priming = true;
                    shared.render_alive.store(true, Ordering::Relaxed);
                }
                _ => {
                    shared.render_alive.store(false, Ordering::Relaxed);
                    // Wait briefly before retrying device re-open (e.g. Bluetooth A2DP/HFP switch).
                    std::thread::sleep(Duration::from_millis(150));
                    if let Ok(mut q) = shared.queue.lock()
                        && q.len() > MAX_RENDER_BYTES / 2
                    {
                        q.clear();
                    }
                    continue;
                }
            }
        }
        if last_dev_check.elapsed() >= Duration::from_millis(1200) {
            last_dev_check = Instant::now();
            if let Some((_, _, _, _, ref cur_id)) = device_state
                && let Some(want_id) = unsafe { default_endpoint_id(eRender) }
                && want_id != *cur_id
            {
                eprintln!("wasapi render default changed; switching to new endpoint");
                if let Some((old_client, _, _, _, _)) = device_state.take() {
                    unsafe {
                        let _ = old_client.Stop();
                    }
                }
                shared.render_alive.store(false, Ordering::Relaxed);
                continue;
            }
        }
        let Some((audio_client, render_client, fmt, buf_frames, _)) = device_state.as_ref() else {
            continue;
        };
        let fmt = *fmt;
        let buf_frames = *buf_frames;
        let align = fmt.block_align();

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
                if audio_client.Start().is_err() {
                    device_state = None;
                    shared.render_alive.store(false, Ordering::Relaxed);
                    continue;
                }
            }
        }
        let mut device_lost = false;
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
            let Ok(padding) = (unsafe { audio_client.GetCurrentPadding() }) else {
                drop(q);
                device_state = None;
                shared.render_alive.store(false, Ordering::Relaxed);
                continue;
            };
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
            let Ok(padding) = (unsafe { audio_client.GetCurrentPadding() }) else {
                device_lost = true;
                break;
            };
            let avail = buf_frames.saturating_sub(padding) as usize;
            if avail == 0 {
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            let write_frames = avail.min(total_frames - offset);
            let Ok(ptr) = (unsafe { render_client.GetBuffer(write_frames as u32) }) else {
                device_lost = true;
                break;
            };
            let bytes_to_copy = write_frames * align;
            let src_start = offset * align;
            // SAFETY: WASAPI GetBuffer grants exclusive write access to bytes_to_copy bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(rendered[src_start..].as_ptr(), ptr, bytes_to_copy);
                if render_client.ReleaseBuffer(write_frames as u32, 0).is_err() {
                    device_lost = true;
                    break;
                }
            }
            shared.touch_output();
            offset += write_frames;
        }
        if device_lost {
            eprintln!("wasapi render device invalidated; re-initializing default endpoint");
            unsafe {
                let _ = audio_client.Stop();
            }
            device_state = None;
            shared.render_alive.store(false, Ordering::Relaxed);
        }
    }
    shared.render_alive.store(false, Ordering::Relaxed);
    if let Some((audio_client, _, _, _, _)) = device_state {
        unsafe {
            let _ = audio_client.Stop();
        }
    }
}

unsafe fn init_wasapi_render() -> Result<(IAudioClient, IAudioRenderClient, PcmFormat, u32, String), String> {
    // SAFETY: COM initialized on render thread.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("render: {e}"))?;
        let (device, id) = get_preferred_endpoint(&enumerator, eRender).map_err(|e| format!("render device: {e}"))?;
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
        Ok((audio_client, render_client, fmt, buf_frames, id))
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
    mic_gate: MicGate,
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
            mic_gate: MicGate::default(),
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
            mic_gate: MicGate::default(),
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
        let mut chunks = Vec::with_capacity(q.len());
        while let Some(chunk) = q.pop_front() {
            chunks.push(chunk);
        }
        drop(q);
        let echo_active = self.renderer.is_echo_active() || self.speech.is_speaking();
        let (out, open) = self.mic_gate.process_chunks(chunks, echo_active, Instant::now());
        if !open {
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
    fn mic_gate_flushes_preroll_preserves_speech_tail_and_suppresses_echo() {
        let mut gate = MicGate::default();
        let t0 = Instant::now();
        // Low ambient noise (peak 40 < 85) outputs zero bytes while buffered in pre-roll.
        let onset = [40i16, -35].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        let (out1, open1) = gate.process_chunks(vec![onset.clone()], false, t0);
        assert!(!open1);
        assert_eq!(out1, vec![0; 4]);

        // Real speech opens the gate and flushes the saved pre-roll onset right before it.
        let speech = [900i16, -800].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        let (out2, open2) = gate.process_chunks(vec![speech.clone()], false, t0 + Duration::from_millis(50));
        assert!(open2);
        let mut expected = onset.clone();
        expected.extend_from_slice(&speech);
        assert_eq!(out2, expected);

        // Brief pause (< 850 ms) passes cleanly so end-of-speech VAD triggers smoothly.
        let tail = [20i16, -15].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        let (out3, open3) = gate.process_chunks(vec![tail.clone()], false, t0 + Duration::from_millis(400));
        assert!(open3);
        assert_eq!(out3, tail);

        // Speaker echo ALWAYS zeroes and clears both holdover and pre-roll.
        let loud_echo = [8000i16, -8000].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>();
        let (out4, open4) = gate.process_chunks(vec![loud_echo], true, t0 + Duration::from_millis(450));
        assert!(!open4);
        assert_eq!(out4, vec![0; 4]);
        assert!(gate.hold_until.is_none());
        assert!(gate.preroll.is_empty());
    }
}
