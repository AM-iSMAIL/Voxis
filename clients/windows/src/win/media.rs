//! Non-blocking Windows media playback state via WinRT SMTC (`GlobalSystemMediaTransportControls`).
//!
//! Runs polling on one lazy background MTA thread (`250 ms` interval) so
//! `current_media_state()` on the session/UI thread is a lock-free-fast `try_lock()`
//! (`0 ms`, never stalls `publish_state`, capture, or input).

use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

const POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_TITLE_CHARS: usize = 80;

fn slot() -> &'static Mutex<Option<String>> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn status_label(status: GlobalSystemMediaTransportControlsSessionPlaybackStatus) -> Option<&'static str> {
    match status {
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => Some("playing"),
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => Some("paused"),
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped => Some("stopped"),
        _ => None,
    }
}

fn query_smtc(manager: &GlobalSystemMediaTransportControlsSessionManager) -> Option<String> {
    let session = manager.GetCurrentSession().ok()?;
    let info = session.GetPlaybackInfo().ok()?;
    let status = status_label(info.PlaybackStatus().ok()?)?;
    let title = session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.join().ok())
        .and_then(|p| p.Title().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let clean: String = title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    if clean.is_empty() {
        Some(status.to_string())
    } else {
        Some(format!("{status}: {clean}"))
    }
}

fn start_poller() {
    static START: Once = Once::new();
    START.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("voxis-smtc".into())
            .spawn(|| {
                // SAFETY: initialize this dedicated worker thread in MTA; ignore if already initialized.
                let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
                let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
                loop {
                    if manager.is_none() {
                        manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                            .ok()
                            .and_then(|op| op.join().ok());
                    }
                    let fresh = manager.as_ref().and_then(query_smtc);
                    if let Ok(mut guard) = slot().lock()
                        && *guard != fresh
                    {
                        *guard = fresh;
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
            });
    });
}

/// Instant non-blocking read of the latest cached OS media state.
pub fn current_media_state() -> Option<String> {
    start_poller();
    slot().try_lock().ok().and_then(|g| g.clone())
}
