//! The real Windows backends. Compiled on Windows only; every decision they
//! make lives in the OS-neutral modules next to this one, tested on any OS.

pub mod audio;
pub mod ax;
pub mod capture;
pub mod creds;
pub mod input;
pub mod jpeg;
pub mod media;
pub mod monitor;
pub mod probe;
pub mod readiness;
pub mod secure_mask;
pub mod shell;
pub mod speech;
pub mod updater;

use voxis_client_core::backend::Backends;
use voxis_client_core::privacy::TargetBinding;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use crate::winlist;

/// Once per process, on the thread that runs the session: per-monitor DPI
/// awareness (every coordinate is a physical pixel) and a COM apartment.
pub fn init() -> Result<(), String> {
    // SAFETY: process-wide settings, called before any window or COM object.
    unsafe {
        // Fails when already set (by a manifest): fine either way.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(format!("COM: {}", windows::core::Error::from(hr)));
        }
    }
    Ok(())
}

/// The app instance for `--private NAME`: the process of the topmost visible
/// window whose executable is NAME.exe (a Store app's through its frame).
/// When none matches, the error lists the windows that were considered.
pub fn find_target(name: &str) -> Result<TargetBinding, String> {
    winlist::find_target_in(
        &probe::raw_windows(),
        name,
        &probe::memo_start_time(),
        &probe::image_path,
        &probe::title,
    )
}

/// Capture, UI Automation, input, process probe, shell, and audio backends.
/// `target` is the bound instance in Private mode; None for full screen.
pub fn backends(target: Option<TargetBinding>, background: bool) -> Result<Backends, String> {
    backends_with_options(target, background, capture::CaptureOptions::default())
}

/// [`backends`] with explicit [`capture::CaptureOptions`] (such as `--max-width`).
pub fn backends_with_options(
    target: Option<TargetBinding>,
    background: bool,
    capture_options: capture::CaptureOptions,
) -> Result<Backends, String> {
    backends_with_audio(
        target,
        background,
        capture_options,
        Box::new(audio::WinAudio::new()),
    )
}

/// [`backends_with_options`] with a shared UI/app [`audio::WinAudio`] instance.
pub fn backends_with_audio(
    target: Option<TargetBinding>,
    background: bool,
    capture_options: capture::CaptureOptions,
    audio_backend: Box<dyn voxis_client_core::backend::AudioBackend>,
) -> Result<Backends, String> {
    let mut b = Backends::new(
        Box::new(capture::WinCapture::with_options(target, capture_options)?),
        Box::new(ax::WinAx::new(background)?),
        Box::new(input::WinInput::default()),
        Box::new(probe::WinProbe),
    );
    b.shell = Box::new(shell::WinShell);
    b.audio = audio_backend;
    Ok(b)
}
