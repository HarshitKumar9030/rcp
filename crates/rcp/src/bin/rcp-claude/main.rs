//! rcp-claude: Claude Code adapter for RCP. No MCP involved.
//!
//!   rcp-claude hook        read one Claude Code hook event on stdin; restore memory into context
//!   rcp-claude checkpoint|recall|propose|complete ...
//!                          native bridge commands the agent runs in its shell to write back
//!   rcp-claude statusline  opt-in status line command: caches usage-limit percentages for the hooks
//!   rcp-claude settings    print a settings file that wires the hooks (prints only; installs nothing)

use rcp_core::adapter::{dispatch, exe_and_home, hooks_json, CLAUDE};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if dispatch(&CLAUDE, &args) {
        return;
    }
    match args.first().map(String::as_str) {
        Some("settings") => {
            let (exe, home) = exe_and_home();
            let mut s = hooks_json(&format!("RCP_HOME='{home}' '{exe}' hook"), &["StopFailure", "Notification"]);
            // Opt-in: the status line is the only place Claude Code exposes usage percentages.
            // Set RCP_STATUSLINE_CMD to keep an existing status line; its output is passed through.
            s["statusLine"] = serde_json::json!({"type": "command", "command": format!("RCP_HOME='{home}' '{exe}' statusline")});
            s["permissions"] = serde_json::json!({"allow": [
                format!("Bash({exe} checkpoint:*)"), format!("Bash({exe} recall:*)"),
                format!("Bash({exe} propose:*)"), format!("Bash({exe} complete:*)")]});
            s["env"] = serde_json::json!({"RCP_HOME": home});
            println!("{}", serde_json::to_string_pretty(&s).unwrap());
        }
        Some("statusline") => rcp_core::adapter::statusline(),
        Some("--version") => println!("rcp-claude {}", env!("CARGO_PKG_VERSION")),
        _ => {
            eprintln!("usage: rcp-claude hook | statusline | checkpoint | recall | propose | complete | settings");
            std::process::exit(2);
        }
    }
}
