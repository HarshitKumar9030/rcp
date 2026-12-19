//! Lifecycle adapter for agent CLIs whose hooks follow the Claude-Code-style
//! contract (JSON on stdin; `hookSpecificOutput.additionalContext` to inject;
//! `decision: block` on Stop/SubagentStop). Verified against Claude Code
//! 2.1.337 and Codex CLI 0.167.0. Each CLI is a `Profile`; the binaries
//! `rcp-claude` and `rcp-codex` only select one.
//!
//! The adapter always connects with the bridge role and never reads the user token.

pub mod bridge;
pub mod hook;
pub mod usage;

use crate::client::{default_home, socket_path, Client, ClientError};
use std::sync::OnceLock;
use std::time::Duration;

pub struct Profile {
    /// `client` value sent in sessions/register (part of a session's stable identity).
    pub client: &'static str,
    /// Prefix for lifecycle evidence kinds, e.g. `claude.SessionStart`.
    pub event_prefix: &'static str,
    /// Command name the model runs to write back.
    pub bin: &'static str,
    /// Prefix of tuning environment variables, e.g. `RCP_CLAUDE_NUDGE_TURNS`.
    pub env_prefix: &'static str,
    pub label: &'static str,
}

pub const CLAUDE: Profile = Profile {
    client: "claude-code",
    event_prefix: "claude",
    bin: "rcp-claude",
    env_prefix: "RCP_CLAUDE",
    label: "Claude Code",
};

pub const CODEX: Profile = Profile {
    client: "codex",
    event_prefix: "codex",
    bin: "rcp-codex",
    env_prefix: "RCP_CODEX",
    label: "Codex",
};

static PROFILE: OnceLock<&'static Profile> = OnceLock::new();

pub fn profile() -> &'static Profile {
    PROFILE.get().copied().unwrap_or(&CLAUDE)
}

impl Profile {
    pub fn kind(&self, hook_event: &str) -> String {
        format!("{}.{hook_event}", self.event_prefix)
    }

    pub fn env(&self, key: &str) -> Option<String> {
        std::env::var(format!("{}_{key}", self.env_prefix)).ok()
    }

    /// How the model should invoke the bridge: the bare name if it is on PATH, else the full path.
    pub fn bridge_cmd(&self) -> String {
        if let Ok(c) = std::env::var("RCP_BRIDGE_CMD") {
            return c;
        }
        let exe = std::env::current_exe().ok();
        let on_path = std::env::var_os("PATH").is_some_and(|p| {
            std::env::split_paths(&p).any(|d| exe.as_ref().is_some_and(|e| d.join(self.bin) == *e))
        });
        match exe {
            Some(e) if !on_path => e.to_string_lossy().to_string(),
            _ => self.bin.into(),
        }
    }
}

pub fn connect() -> Result<Client, ClientError> {
    let home = default_home();
    let p = profile();
    let timeout = p
        .env("TIMEOUT_MS")
        .or_else(|| std::env::var("RCP_ADAPTER_TIMEOUT_MS").ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000u64);
    Client::open(&socket_path(&home), p.bin, None, Duration::from_millis(timeout))
}

/// Entry point for an adapter binary. Returns false if `cmd` is not an adapter command.
pub fn dispatch(p: &'static Profile, args: &[String]) -> bool {
    let _ = PROFILE.set(p);
    let cmd = args.first().map(String::as_str).unwrap_or("");
    match cmd {
        "hook" => hook::run(),
        "checkpoint" | "recall" | "propose" | "complete" => bridge::run(cmd, &args[1..]),
        _ => return false,
    }
    true
}

/// Hook config in the shared JSON shape (`{"hooks": {Event: [{hooks: [{type, command, timeout}]}]}}`).
/// `extra` adds CLI-specific events (Claude Code: StopFailure, Notification).
pub fn hooks_json(command: &str, extra: &[&str]) -> serde_json::Value {
    let one = || serde_json::json!([{"hooks": [{"type": "command", "command": command, "timeout": 10}]}]);
    let mut h = serde_json::Map::new();
    for ev in ["SessionStart", "UserPromptSubmit", "SubagentStart", "SubagentStop", "PreCompact", "PostCompact", "Stop", "SessionEnd"]
        .iter()
        .chain(extra)
    {
        h.insert((*ev).into(), one());
    }
    serde_json::json!({"hooks": h})
}

pub fn exe_and_home() -> (String, String) {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| profile().bin.into());
    (exe, default_home().to_string_lossy().to_string())
}

/// `rcp-claude statusline`: cache the status line's `rate_limits` for the hooks (Claude Code
/// gives hooks no usage figures), then print the user's own status line if
/// `RCP_STATUSLINE_CMD` is set, else a short usage line. No socket call: it must stay fast.
pub fn statusline() {
    use std::io::{Read, Write};
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let input: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    let u = input.get("rate_limits").filter(|v| v.is_object()).map(usage::from_claude_rate_limits);
    if let (Some(u), Some(sid)) = (&u, input["session_id"].as_str()) {
        usage::cache_write(profile().client, sid, u, crate::time::Clock::System.now_ms());
    }
    if let Ok(cmd) = std::env::var("RCP_STATUSLINE_CMD") {
        if let Ok(mut child) = std::process::Command::new("sh").arg("-c").arg(&cmd).stdin(std::process::Stdio::piped()).spawn() {
            if let Some(mut si) = child.stdin.take() {
                let _ = si.write_all(raw.as_bytes());
            }
            let _ = child.wait();
            return;
        }
    }
    match u.filter(|u| !u.windows.is_empty()) {
        Some(u) => println!("RCP · {}", u.windows.iter().map(|w| format!("{} {:.0}%", w.name, w.used_percent)).collect::<Vec<_>>().join(" · ")),
        None => println!("RCP"),
    }
}
