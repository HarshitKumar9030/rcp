//! rcp-claude: Claude Code adapter for RCP. No MCP involved.
//!
//!   rcp-claude hook        read one Claude Code hook event on stdin; restore memory into context
//!   rcp-claude checkpoint|recall|propose|complete ...
//!                          native bridge commands the agent runs in its shell to write back
//!   rcp-claude settings    print a hooks settings snippet that wires this binary (prints only)
//!
//! Every path connects with the bridge role; the adapter never reads the user token.

mod bridge;
mod hook;

use rcp_core::client::{default_home, socket_path, Client, ClientError};
use std::time::Duration;

pub const CLIENT: &str = "claude-code";

/// How the model should invoke the bridge: `rcp-claude` if it is on PATH, else its full path.
pub fn bridge_cmd() -> String {
    if let Ok(c) = std::env::var("RCP_BRIDGE_CMD") {
        return c;
    }
    let exe = std::env::current_exe().ok();
    let on_path = std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| exe.as_ref().is_some_and(|e| d.join("rcp-claude") == *e))
    });
    match exe {
        Some(e) if !on_path => e.to_string_lossy().to_string(),
        _ => "rcp-claude".into(),
    }
}

pub fn connect() -> Result<Client, ClientError> {
    let home = default_home();
    let timeout = std::env::var("RCP_CLAUDE_TIMEOUT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000u64);
    Client::open(&socket_path(&home), "rcp-claude", None, Duration::from_millis(timeout))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().cloned().unwrap_or_default();
    match cmd.as_str() {
        "hook" => hook::main(),
        "checkpoint" | "recall" | "propose" | "complete" => bridge::main(&cmd, &args[1..]),
        "settings" => settings(),
        "--version" => println!("rcp-claude {}", env!("CARGO_PKG_VERSION")),
        _ => {
            eprintln!("usage: rcp-claude hook | checkpoint | recall | propose | complete | settings");
            std::process::exit(2);
        }
    }
}

/// Print (never install) a settings file that points Claude Code's hooks at this binary.
fn settings() {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "rcp-claude".into());
    let home = default_home().to_string_lossy().to_string();
    let cmd = format!("RCP_HOME='{home}' '{exe}' hook");
    let hook = || serde_json::json!([{"hooks": [{"type": "command", "command": cmd, "timeout": 10}]}]);
    let settings = serde_json::json!({
        "hooks": {
            "SessionStart": hook(), "UserPromptSubmit": hook(), "SubagentStart": hook(),
            "SubagentStop": hook(), "PreCompact": hook(), "PostCompact": hook(),
            "Stop": hook(), "SessionEnd": hook(),
        },
        "permissions": {"allow": [format!("Bash({exe} checkpoint:*)"), format!("Bash({exe} recall:*)"),
                                  format!("Bash({exe} propose:*)"), format!("Bash({exe} complete:*)")]},
        "env": {"RCP_HOME": home}
    });
    println!("{}", serde_json::to_string_pretty(&settings).unwrap());
}
