//! Agent CLI account probing (`codex`, `claude`, `agy`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

use super::CHATGPT_PROVIDER_NAME;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AgentCli {
    Codex,
    Claude,
    Antigravity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentAccount {
    Checking,
    Missing,
    SignedIn,
    ApiKeyOnly,
    SignedOut,
    Unknown,
    TimedOut,
}

impl AgentAccount {
    pub fn signed_in(self) -> bool {
        self == AgentAccount::SignedIn
    }
}

impl AgentCli {
    pub const ALL: [AgentCli; 3] = [AgentCli::Codex, AgentCli::Claude, AgentCli::Antigravity];

    pub fn binary(self) -> &'static str {
        match self {
            AgentCli::Codex => "codex",
            AgentCli::Claude => "claude",
            AgentCli::Antigravity => "agy",
        }
    }

    pub fn account_name(self) -> &'static str {
        match self {
            AgentCli::Codex => "ChatGPT",
            AgentCli::Claude => "Claude",
            AgentCli::Antigravity => "Antigravity",
        }
    }

    pub fn route_provider(self) -> (&'static str, bool) {
        match self {
            AgentCli::Codex => (CHATGPT_PROVIDER_NAME, false),
            AgentCli::Claude => ("Anthropic", true),
            AgentCli::Antigravity => ("Gemini", true),
        }
    }

    pub fn card_line(self) -> &'static str {
        match self {
            AgentCli::Codex => "Your ChatGPT plan through the Codex CLI. No API key.",
            AgentCli::Claude => "Anthropic lets only its own apps use a Claude plan. Add an Anthropic API key instead.",
            AgentCli::Antigravity => "Voxis cannot use Antigravity yet. A Gemini API key works today.",
        }
    }

    pub fn button_title(self) -> &'static str {
        match self {
            AgentCli::Codex => "Use ChatGPT",
            AgentCli::Claude => "Add Anthropic key",
            AgentCli::Antigravity => "Add Gemini key",
        }
    }

    pub fn status_args(self) -> &'static [&'static str] {
        match self {
            AgentCli::Codex => &["login", "status"],
            AgentCli::Claude => &["auth", "status"],
            AgentCli::Antigravity => &["login", "--status"],
        }
    }

    pub fn classify(self, exit_code: i32, output: &str) -> AgentAccount {
        match self {
            AgentCli::Codex => {
                let low = output.to_ascii_lowercase();
                if exit_code != 0 || low.contains("not logged in") {
                    AgentAccount::SignedOut
                } else if low.contains("chatgpt") {
                    AgentAccount::SignedIn
                } else if low.contains("api key") {
                    AgentAccount::ApiKeyOnly
                } else {
                    AgentAccount::Unknown
                }
            }
            AgentCli::Claude => {
                if exit_code != 0 {
                    return AgentAccount::SignedOut;
                }
                if let (Some(s), Some(e)) = (output.find('{'), output.rfind('}'))
                    && s <= e
                    && let Ok(j) = serde_json::from_str::<Value>(&output[s..=e])
                    && let Some(logged_in) = j.get("loggedIn").and_then(Value::as_bool)
                {
                    return if logged_in {
                        AgentAccount::SignedIn
                    } else {
                        AgentAccount::SignedOut
                    };
                }
                AgentAccount::Unknown
            }
            AgentCli::Antigravity => {
                if exit_code == 0 {
                    AgentAccount::SignedIn
                } else {
                    AgentAccount::SignedOut
                }
            }
        }
    }
}

pub fn find_cli_executable(cli: AgentCli) -> Option<PathBuf> {
    if cli == AgentCli::Codex
        && let Ok(explicit) = std::env::var("VOXIS_CODEX_BIN")
    {
        let p = PathBuf::from(explicit.trim());
        if p.is_absolute() && p.is_file() {
            return Some(p);
        }
        return None;
    }
    let cwd = std::env::current_dir().ok();
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join("AppData").join("Roaming").join("npm"));
        dirs.push(home.join("AppData").join("Local").join("Programs"));
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&path_os) {
            if p.is_absolute() && cwd.as_ref() != Some(&p) {
                dirs.push(p);
            }
        }
    }
    let bin = cli.binary();
    let names = [format!("{bin}.exe"), format!("{bin}.cmd"), bin.to_string()];
    for dir in dirs {
        for name in &names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn probe_agent_accounts() -> BTreeMap<AgentCli, AgentAccount> {
    use std::process::{Command, Stdio};
    let mut handles = Vec::new();
    for cli in AgentCli::ALL {
        handles.push(std::thread::spawn(move || {
            let Some(exe) = find_cli_executable(cli) else {
                return (cli, AgentAccount::Missing);
            };
            let is_cmd = exe
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
            let mut cmd = if is_cmd {
                let mut c = Command::new("cmd.exe");
                c.arg("/C").arg(&exe);
                c
            } else {
                Command::new(&exe)
            };
            cmd.args(cli.status_args())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            let Ok(mut child) = cmd.spawn() else {
                return (cli, AgentAccount::Missing);
            };
            let start = std::time::Instant::now();
            loop {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                if start.elapsed() >= std::time::Duration::from_secs(5) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (cli, AgentAccount::TimedOut);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let out = child.wait_with_output();
            match out {
                Ok(o) => {
                    let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
                    text.push('\n');
                    text.push_str(&String::from_utf8_lossy(&o.stderr));
                    (cli, cli.classify(o.status.code().unwrap_or(1), &text))
                }
                Err(_) => (cli, AgentAccount::Unknown),
            }
        }));
    }
    let mut map = BTreeMap::new();
    for h in handles {
        if let Ok((cli, acc)) = h.join() {
            map.insert(cli, acc);
        }
    }
    map
}
