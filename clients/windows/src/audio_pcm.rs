//! Pure PCM audio conversion, 40 ms chunking, dBFS level metering, and
//! capture stall watchdog. Tested on any OS; `win::audio` drives WASAPI.

use std::collections::VecDeque;

pub const TARGET_SAMPLE_RATE: u32 = 24_000;
pub const CHUNK_MS: u32 = 40;
pub const CHUNK_SAMPLES: usize = (TARGET_SAMPLE_RATE * CHUNK_MS / 1000) as usize; // 960 samples
pub const CHUNK_BYTES: usize = CHUNK_SAMPLES * 2; // 1920 bytes (24 kHz mono i16 LE)

pub const STALL_WARN_S: f64 = 2.0;
pub const STALL_HARD_S: f64 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub is_float: bool,
    pub bits_per_sample: u16,
}

impl PcmFormat {
    pub fn bytes_per_sample(&self) -> usize {
        (self.bits_per_sample as usize) / 8
    }

    pub fn block_align(&self) -> usize {
        self.bytes_per_sample() * self.channels as usize
    }
}

/// Decode one mono sample in `[-1.0, 1.0]` from frame `frame_idx`.
/// For >2 discrete channels (e.g. spatial mics), takes channel 0 so unused
/// silent channels do not dilute the mic signal.
fn read_mono_sample(bytes: &[u8], fmt: PcmFormat, frame_idx: usize) -> f64 {
    let align = fmt.block_align();
    let bps = fmt.bytes_per_sample();
    if align == 0 || bps == 0 {
        return 0.0;
    }
    let base = frame_idx * align;
    let read_ch = |ch: usize| -> f64 {
        let o = base + ch * bps;
        if o + bps > bytes.len() {
            return 0.0;
        }
        if fmt.is_float && bps == 4 {
            let v = f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as f64;
            if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 }
        } else if !fmt.is_float && bps == 2 {
            let v = i16::from_le_bytes(bytes[o..o + 2].try_into().unwrap());
            v as f64 / 32768.0
        } else if !fmt.is_float && bps == 3 {
            let raw = (bytes[o] as i32) | ((bytes[o + 1] as i32) << 8) | ((bytes[o + 2] as i8 as i32) << 16);
            raw as f64 / 8_388_608.0
        } else if !fmt.is_float && bps == 4 {
            let v = i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
            v as f64 / 2_147_483_648.0
        } else {
            0.0
        }
    };
    match fmt.channels {
        0 => 0.0,
        1 => read_ch(0),
        2 => (read_ch(0) + read_ch(1)) * 0.5,
        _ => read_ch(0),
    }
}

/// Resample arbitrary WASAPI capture buffer (float32 or PCM16/24/32, any rate
/// and channel count) into 24 kHz mono `i16` samples, maintaining `phase`
/// smoothly across callback boundaries.
pub fn resample_to_24k_mono(input: &[u8], fmt: PcmFormat, phase: &mut f64) -> Vec<i16> {
    let align = fmt.block_align();
    if align == 0 || fmt.sample_rate == 0 || input.len() < align {
        return Vec::new();
    }
    let frames = input.len() / align;
    if fmt.sample_rate == TARGET_SAMPLE_RATE && !fmt.is_float && fmt.channels == 1 && fmt.bits_per_sample == 16 {
        *phase = 0.0;
        return input[..frames * 2]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
    }
    let step = fmt.sample_rate as f64 / TARGET_SAMPLE_RATE as f64;
    let est = ((frames as f64 / step).ceil() as usize) + 2;
    let mut out = Vec::with_capacity(est);
    let mut pos = *phase;
    while pos < frames as f64 {
        let i0 = pos.floor() as usize;
        let frac = pos - i0 as f64;
        let s0 = read_mono_sample(input, fmt, i0);
        let s1 = if i0 + 1 < frames {
            read_mono_sample(input, fmt, i0 + 1)
        } else {
            s0
        };
        let sample = s0 + (s1 - s0) * frac;
        let q = (sample * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        out.push(q);
        pos += step;
    }
    *phase = pos - frames as f64;
    out
}

/// Resample 24 kHz mono i16 LE PCM into a WASAPI render mix format (any rate,
/// channels, float32 or PCM16).
pub fn resample_24k_mono_to_render(pcm_le: &[u8], fmt: PcmFormat, phase: &mut f64) -> Vec<u8> {
    let mut prev = 0.0f64;
    resample_24k_mono_to_render_continuous(pcm_le, fmt, phase, &mut prev, false)
}

/// Resample 24 kHz mono i16 LE PCM into a WASAPI render mix format while carrying
/// the previous boundary sample smoothly across chunk calls (eliminates chunk clicks).
pub fn resample_24k_mono_to_render_continuous(
    pcm_le: &[u8],
    fmt: PcmFormat,
    phase: &mut f64,
    prev_sample: &mut f64,
    has_prev: bool,
) -> Vec<u8> {
    let in_frames = pcm_le.len() / 2;
    let align = fmt.block_align();
    if in_frames == 0 || align == 0 || fmt.sample_rate == 0 {
        return Vec::new();
    }
    let step = TARGET_SAMPLE_RATE as f64 / fmt.sample_rate as f64;
    let est_frames = ((in_frames as f64 / step).ceil() as usize) + 2;
    let mut out = Vec::with_capacity(est_frames * align);
    let mut pos = *phase;
    let sample_at = |i: usize| -> f64 {
        let o = i * 2;
        i16::from_le_bytes([pcm_le[o], pcm_le[o + 1]]) as f64 / 32768.0
    };
    while pos < in_frames as f64 {
        let (s0, s1, frac) = if pos < 0.0 && has_prev {
            let frac = pos + 1.0;
            (*prev_sample, sample_at(0), frac.clamp(0.0, 1.0))
        } else {
            let clamped = pos.max(0.0);
            let i0 = (clamped.floor() as usize).min(in_frames - 1);
            let frac = clamped - i0 as f64;
            let a = sample_at(i0);
            let b = if i0 + 1 < in_frames { sample_at(i0 + 1) } else { a };
            (a, b, frac)
        };
        let val = (s0 + (s1 - s0) * frac).clamp(-1.0, 1.0);
        for _ in 0..fmt.channels {
            if fmt.is_float && fmt.bits_per_sample == 32 {
                out.extend_from_slice(&(val as f32).to_le_bytes());
            } else if !fmt.is_float && fmt.bits_per_sample == 16 {
                let q = (val * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
                out.extend_from_slice(&q.to_le_bytes());
            } else if !fmt.is_float && fmt.bits_per_sample == 32 {
                let q = (val * 2_147_483_647.0).round().clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                out.extend_from_slice(&q.to_le_bytes());
            } else {
                out.extend(std::iter::repeat_n(0, fmt.bytes_per_sample()));
            }
        }
        pos += step;
    }
    *prev_sample = sample_at(in_frames - 1);
    *phase = pos - in_frames as f64;
    out
}

/// Accumulates 24 kHz mono `i16` samples and emits fixed 40 ms (`1920`-byte)
/// little-endian PCM16 chunks.
#[derive(Debug, Default)]
pub struct PcmChunker {
    pending: VecDeque<i16>,
}

impl PcmChunker {
    pub fn push_samples(&mut self, samples: &[i16]) -> Vec<Vec<u8>> {
        self.pending.extend(samples.iter().copied());
        let mut chunks = Vec::new();
        while self.pending.len() >= CHUNK_SAMPLES {
            let mut bytes = Vec::with_capacity(CHUNK_BYTES);
            for _ in 0..CHUNK_SAMPLES {
                let s = self.pending.pop_front().unwrap();
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            chunks.push(bytes);
        }
        chunks
    }

    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        let mut bytes = Vec::with_capacity(self.pending.len() * 2);
        while let Some(s) = self.pending.pop_front() {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Some(bytes)
    }

    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

/// Normalized RMS level in `0.0..=1.0`, mapping `-50..=0 dBFS` linearly.
pub fn rms_level(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|&s| {
            let f = s as f64 / 32768.0;
            f * f
        })
        .sum();
    let rms = (sum / samples.len() as f64).sqrt();
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 50.0) / 50.0).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallStatus {
    Healthy,
    Warned,
    HardStalled,
    Recovered,
}

/// Tracks microphone PCM arrival and fires 2s soft warning / 12s hard stall
/// thresholds (matching macOS `MicrophoneAudioWatch`).
#[derive(Debug, Clone)]
pub struct MicStallWatchdog {
    warn_s: f64,
    hard_s: f64,
    started_at: Option<f64>,
    last_pcm_at: Option<f64>,
    warned: bool,
    hard_stalled: bool,
}

impl Default for MicStallWatchdog {
    fn default() -> Self {
        Self::new(STALL_WARN_S, STALL_HARD_S)
    }
}

impl MicStallWatchdog {
    pub fn new(warn_s: f64, hard_s: f64) -> Self {
        MicStallWatchdog {
            warn_s,
            hard_s,
            started_at: None,
            last_pcm_at: None,
            warned: false,
            hard_stalled: false,
        }
    }

    pub fn start(&mut self, now_s: f64) {
        self.started_at = Some(now_s);
        self.last_pcm_at = None;
        self.warned = false;
        self.hard_stalled = false;
    }

    pub fn stop(&mut self) {
        self.started_at = None;
        self.last_pcm_at = None;
        self.warned = false;
        self.hard_stalled = false;
    }

    /// Record a PCM callback; returns `Some(StallStatus::Recovered)` if a stall
    /// had previously been reported.
    pub fn on_pcm(&mut self, now_s: f64) -> Option<StallStatus> {
        self.started_at?;
        self.last_pcm_at = Some(now_s);
        let was_stalled = self.warned || self.hard_stalled;
        self.warned = false;
        self.hard_stalled = false;
        was_stalled.then_some(StallStatus::Recovered)
    }

    /// Poll watchdog at `now_s`; reports `Warned` once at `2.0s` and
    /// `HardStalled` once at `12.0s`.
    pub fn check(&mut self, now_s: f64) -> StallStatus {
        let Some(start) = self.started_at else {
            return StallStatus::Healthy;
        };
        let elapsed = now_s - self.last_pcm_at.unwrap_or(start);
        if elapsed >= self.hard_s {
            self.hard_stalled = true;
            self.warned = true;
            return StallStatus::HardStalled;
        }
        if elapsed >= self.warn_s {
            self.warned = true;
            return StallStatus::Warned;
        }
        StallStatus::Healthy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_48k_stereo_float_to_24k_mono_40ms_chunks() {
        let fmt = PcmFormat {
            sample_rate: 48_000,
            channels: 2,
            is_float: true,
            bits_per_sample: 32,
        };
        // 1920 input frames at 48 kHz = 40 ms -> 960 output samples = 1920 bytes
        let mut raw = Vec::with_capacity(1920 * 8);
        for _ in 0..1920 {
            raw.extend_from_slice(&0.5f32.to_le_bytes());
            raw.extend_from_slice(&0.5f32.to_le_bytes());
        }
        let mut phase = 0.0;
        let mono = resample_to_24k_mono(&raw, fmt, &mut phase);
        assert_eq!(mono.len(), CHUNK_SAMPLES);
        assert!((mono[0] - 16383).abs() <= 2);

        let mut chunker = PcmChunker::default();
        let chunks = chunker.push_samples(&mono);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), CHUNK_BYTES);
        assert!(chunker.flush().is_none());
    }

    #[test]
    fn rms_level_maps_dbfs_window() {
        assert_eq!(rms_level(&[]), 0.0);
        assert_eq!(rms_level(&[0, 0, 0]), 0.0);
        let full = vec![32767i16; 100];
        assert!((rms_level(&full) - 1.0).abs() < 0.01);
        let quiet = vec![100i16; 100]; // ~ -50 dBFS
        assert!(rms_level(&quiet) < 0.05);
    }

    #[test]
    fn stall_watchdog_detects_2s_warn_12s_hard_and_recovery() {
        let mut w = MicStallWatchdog::default();
        w.start(10.0);
        assert_eq!(w.check(11.5), StallStatus::Healthy);
        assert_eq!(w.check(12.0), StallStatus::Warned);
        assert_eq!(w.check(22.0), StallStatus::HardStalled);
        assert_eq!(w.on_pcm(22.5), Some(StallStatus::Recovered));
        assert_eq!(w.check(23.0), StallStatus::Healthy);
    }

    #[test]
    fn render_resampler_upsamples_24k_to_48k_stereo() {
        let mut pcm = Vec::new();
        for _ in 0..240 {
            pcm.extend_from_slice(&16384i16.to_le_bytes());
        }
        let target = PcmFormat {
            sample_rate: 48_000,
            channels: 2,
            is_float: true,
            bits_per_sample: 32,
        };
        let mut phase = 0.0;
        let out = resample_24k_mono_to_render(&pcm, target, &mut phase);
        assert_eq!(out.len(), 480 * 8);
    }

    #[test]
    fn continuous_resampler_carries_previous_sample_across_chunks() {
        let target = PcmFormat {
            sample_rate: 48_000,
            channels: 1,
            is_float: true,
            bits_per_sample: 32,
        };
        let mut c1 = Vec::new();
        for s in [0i16, 16384i16] {
            c1.extend_from_slice(&s.to_le_bytes());
        }
        let mut c2 = Vec::new();
        c2.extend_from_slice(&16384i16.to_le_bytes());

        let mut phase = 0.0;
        let mut prev = 0.0;
        let out1 = resample_24k_mono_to_render_continuous(&c1, target, &mut phase, &mut prev, false);
        let out2 = resample_24k_mono_to_render_continuous(&c2, target, &mut phase, &mut prev, true);
        assert!(!out1.is_empty());
        assert_eq!(out2.len(), 8);
        let first_of_chunk2 = f32::from_le_bytes(out2[0..4].try_into().unwrap());
        assert!(
            (first_of_chunk2 - 0.5).abs() < 0.01,
            "expected smooth carry ~0.5, got {first_of_chunk2}"
        );
    }
}
