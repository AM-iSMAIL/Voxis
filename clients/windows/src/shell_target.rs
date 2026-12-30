//! Pure target validation, URL safety checks, well-known folder aliases,
//! and Private-mode browser/app policies for `ShellBackend::open_target`.

use voxis_client_core::protocol::Mode;
use voxis_client_core::session::{validate_open_url, validate_open_url_max};

use crate::winlist;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlScheme {
    Http,
    Https,
    Mailto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenIntent {
    Url { url: String, scheme: UrlScheme },
    UrlInBrowser { url: String, browser: String },
    FolderOrApp { target: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownFolder {
    Home,
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
}

pub const KNOWN_BROWSERS: [&str; 13] = [
    "msedge",
    "chrome",
    "firefox",
    "brave",
    "opera",
    "vivaldi",
    "arc",
    "waterfox",
    "iexplore",
    "chromium",
    "floorp",
    "librewolf",
    "zen",
];

pub fn is_known_browser(name: &str) -> bool {
    KNOWN_BROWSERS.iter().any(|b| winlist::exe_matches(name, b))
}

pub fn known_folder_alias(name: &str) -> Option<KnownFolder> {
    match name.trim().to_ascii_lowercase().as_str() {
        "home" | "home folder" => Some(KnownFolder::Home),
        "desktop" => Some(KnownFolder::Desktop),
        "documents" | "my documents" => Some(KnownFolder::Documents),
        "downloads" => Some(KnownFolder::Downloads),
        "music" | "my music" => Some(KnownFolder::Music),
        "pictures" | "my pictures" => Some(KnownFolder::Pictures),
        "videos" | "movies" | "my videos" => Some(KnownFolder::Videos),
        _ => None,
    }
}

/// Validate a URL for `open`, reusing `voxis-client-core`'s URL/scheme validator.
/// Returns `Ok(None)` for plain app names, filesystem paths (`C:\...`, UNC `\\...`),
/// and folder aliases.
pub fn validate_url(target: &str) -> Result<Option<(String, UrlScheme)>, String> {
    let text = target.trim();
    let Some(scheme_str) = validate_open_url(text)? else {
        return Ok(None);
    };
    let scheme = match scheme_str.as_str() {
        "http" => UrlScheme::Http,
        "https" => UrlScheme::Https,
        "mailto" => UrlScheme::Mailto,
        _ => return Err("open_scheme_refused: use an HTTP or HTTPS link or a mailto draft".into()),
    };
    Ok(Some((text.to_string(), scheme)))
}

/// Only launch actual native `.exe` binaries as browsers so `.cmd`/`.bat`/script
/// shims can never pass a URL through `cmd.exe` shell interpretation.
pub fn is_safe_browser_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return false;
    }
    let file_name = trimmed.rsplit(['\\', '/']).next().unwrap_or("");
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && ext.eq_ignore_ascii_case("exe")
}

/// Restrict external shell URI launching in the desktop UI to `https://` and `ms-settings:`.
pub fn validate_external_shell_uri(uri: &str) -> Result<String, String> {
    let trimmed = uri.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`' | '<' | '>'))
    {
        return Err("open_invalid_url: unsafe characters in external URI".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") {
        let Some(scheme) = validate_open_url_max(trimmed, 512)? else {
            return Err("open_scheme_refused: invalid external https URI".into());
        };
        if scheme != "https" {
            return Err("open_scheme_refused: external shell URI must use https:// or ms-settings:".into());
        }
        return Ok(trimmed.to_string());
    }
    if let Some(rest) = lower.strip_prefix("ms-settings:") {
        if rest.len() > 128
            || !rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err("open_invalid_url: malformed ms-settings URI".into());
        }
        return Ok(trimmed.to_string());
    }
    Err("open_scheme_refused: external shell URI must use https:// or ms-settings:".into())
}

/// Enforce mode & Private-mode target binding rules for `open_target`.
pub fn classify_open(target: &str, mode: Mode, bound_app: Option<&str>) -> Result<OpenIntent, String> {
    if mode == Mode::Guide {
        return Err("bad_command: guide mode never acts".into());
    }
    if let Some((url, scheme)) = validate_url(target)? {
        if let Some(bound) = bound_app {
            match scheme {
                UrlScheme::Mailto => return Err("off_target_app".into()),
                UrlScheme::Http | UrlScheme::Https => {
                    if !is_known_browser(bound) {
                        return Err("off_target_app".into());
                    }
                    return Ok(OpenIntent::UrlInBrowser {
                        url,
                        browser: bound.to_string(),
                    });
                }
            }
        }
        return Ok(OpenIntent::Url { url, scheme });
    }
    let clean = target.trim().to_string();
    if let Some(bound) = bound_app
        && !winlist::exe_matches(&clean, bound)
        && !clean.eq_ignore_ascii_case(bound.trim())
    {
        return Err("off_target_app".into());
    }
    Ok(OpenIntent::FolderOrApp { target: clean })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_urls_and_blocks_unsafe_schemes() {
        assert_eq!(
            validate_url("https://example.com/a?x=1").unwrap(),
            Some(("https://example.com/a?x=1".into(), UrlScheme::Https))
        );
        assert_eq!(
            validate_url("mailto:a@example.com?subject=Hi").unwrap(),
            Some(("mailto:a@example.com?subject=Hi".into(), UrlScheme::Mailto))
        );
        assert_eq!(validate_url(r"C:\Users\runneradmin\Downloads").unwrap(), None);
        assert_eq!(validate_url("Downloads").unwrap(), None);
        assert!(
            validate_url("file:///C:/Windows/System32/cmd.exe")
                .unwrap_err()
                .contains("open_scheme_refused")
        );
        assert!(validate_url("ms-msdt:foo").unwrap_err().contains("open_scheme_refused"));
        assert!(
            validate_url("https://user:pass@example.com")
                .unwrap_err()
                .contains("open_invalid_url")
        );
    }

    #[test]
    fn private_mode_restricts_urls_and_apps() {
        assert_eq!(
            classify_open("mailto:a@example.com", Mode::Drive, Some("msedge")),
            Err("off_target_app".into())
        );
        assert_eq!(
            classify_open("https://example.com", Mode::Drive, Some("notepad")),
            Err("off_target_app".into())
        );
        assert_eq!(
            classify_open("https://example.com", Mode::Background, Some("msedge")),
            Ok(OpenIntent::UrlInBrowser {
                url: "https://example.com".into(),
                browser: "msedge".into()
            })
        );
        assert_eq!(
            classify_open("calc", Mode::Drive, Some("notepad")),
            Err("off_target_app".into())
        );
        assert_eq!(
            classify_open("notepad", Mode::DryRun, Some("notepad")),
            Ok(OpenIntent::FolderOrApp {
                target: "notepad".into()
            })
        );
    }

    #[test]
    fn resolves_well_known_folder_aliases() {
        assert_eq!(known_folder_alias("Downloads"), Some(KnownFolder::Downloads));
        assert_eq!(known_folder_alias("home folder"), Some(KnownFolder::Home));
        assert_eq!(known_folder_alias("Videos"), Some(KnownFolder::Videos));
        assert_eq!(known_folder_alias("notepad"), None);
    }

    #[test]
    fn phase7_malicious_urls_quotes_cmd_bat_browsers_and_external_uris_rejected() {
        // Quotations (raw or percent-encoded) and tag chars rejected in all URL validators.
        for bad_url in [
            "https://example.com/\"foo",
            "https://example.com/'foo",
            "https://example.com/`whoami`",
            "https://example.com/%22--gpu-launcher=calc",
            "https://example.com/%27test",
            "https://example.com/%60id%60",
            "mailto:a@example.com?subject=\"hi\"",
        ] {
            assert!(validate_url(bad_url).is_err(), "validate_url accepted {bad_url}");
            assert!(
                validate_external_shell_uri(bad_url).is_err(),
                "validate_external_shell_uri accepted {bad_url}"
            );
        }

        // Browser path safety blocks .cmd / .bat / scripts while permitting .exe.
        assert!(is_safe_browser_path(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        ));
        assert!(is_safe_browser_path(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.EXE"
        ));
        assert!(!is_safe_browser_path(r"C:\temp\chrome.cmd"));
        assert!(!is_safe_browser_path(r"C:\temp\msedge.BAT"));
        assert!(!is_safe_browser_path(r"C:\temp\chrome.ps1"));
        assert!(!is_safe_browser_path(r"C:\temp\chrome"));
        assert!(!is_safe_browser_path(".exe"));

        // External shell URI launcher allows ONLY https:// and valid ms-settings: URIs.
        assert_eq!(
            validate_external_shell_uri("https://github.com/org/repo/releases/tag/v1.0").unwrap(),
            "https://github.com/org/repo/releases/tag/v1.0"
        );
        assert_eq!(
            validate_external_shell_uri("ms-settings:privacy-microphone").unwrap(),
            "ms-settings:privacy-microphone"
        );
        assert_eq!(validate_external_shell_uri("ms-settings:").unwrap(), "ms-settings:");
        for disallowed in [
            "http://example.com",
            "file:///C:/Windows/System32/calc.exe",
            "ms-msdt:id PCWDiagnostic /skip force",
            "javascript:alert(1)",
            "mailto:user@example.com",
            r"C:\Windows\System32\cmd.exe",
            "ms-settings:privacy/../../evil",
            "ms-settings:privacy?x=1",
            "ms-settings:\"evil\"",
        ] {
            assert!(
                validate_external_shell_uri(disallowed).is_err(),
                "allowed disallowed external URI {disallowed}"
            );
        }
    }
}
