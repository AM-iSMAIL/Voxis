//! Voxis desktop application binary (`voxis-app.exe`):
//! - Default: Windows system tray app + Command Box + Onboarding + Settings + History + 60Hz Overlay
//! - `--self-test <DIR>`: non-interactive end-to-end verification + 6 PNGs + `result.json` + `brain.log`
//! - `--shot <NAME> [--out <PATH>] [--theme light|dark]`: isolated PNG preview render

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;

fn main() {
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let code = dispatch(&args);
        std::process::exit(code);
    }
    #[cfg(not(windows))]
    {
        eprintln!("voxis-app runs on Windows.");
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn dispatch(args: &[String]) -> i32 {
    let mut i = 0usize;
    let mut self_test_dir: Option<PathBuf> = None;
    let mut shot_name: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut theme: Option<String> = None;

    while i < args.len() {
        match args[i].as_str() {
            "--self-test" => {
                let Some(dir) = args.get(i + 1) else {
                    eprintln!("usage: voxis-app --self-test <DIR>");
                    return 2;
                };
                self_test_dir = Some(PathBuf::from(dir));
                i += 2;
            }
            "--shot" => {
                let Some(name) = args.get(i + 1) else {
                    eprintln!("usage: voxis-app --shot <NAME> [--out <PATH>] [--theme light|dark]");
                    return 2;
                };
                shot_name = Some(name.clone());
                i += 2;
            }
            "--out" => {
                let Some(p) = args.get(i + 1) else {
                    eprintln!("--out requires a file path");
                    return 2;
                };
                out_path = Some(PathBuf::from(p));
                i += 2;
            }
            "--theme" => {
                let Some(t) = args.get(i + 1) else {
                    eprintln!("--theme requires light|dark|hc");
                    return 2;
                };
                theme = Some(t.clone());
                i += 2;
            }
            "-h" | "--help" => {
                println!(
                    "voxis-app\n\n  \
                     (default)                              Launch Voxis tray & companion overlay\n  \
                     --self-test <DIR>                      Run non-interactive self-test & PNG screenshots\n  \
                     --shot <NAME> [--out PATH] [--theme]   Render sample UI PNG without mutating user data"
                );
                return 0;
            }
            other => {
                eprintln!("Unknown argument: {other}");
                return 2;
            }
        }
    }

    if let Some(dir) = self_test_dir {
        return voxis_windows::ui::selftest::run_self_test(&dir);
    }
    if let Some(name) = shot_name {
        return voxis_windows::ui::selftest::run_shot(&name, out_path.as_deref(), theme.as_deref());
    }

    // Interactive desktop app: init DPI awareness & apartment COM, then run tray loop
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }
    voxis_windows::ui::app_runtime::run_app()
}
