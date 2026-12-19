//! Lifecycle hook handler shared by agent CLIs with Claude-Code-style hooks
//! (Claude Code, Codex). One process per hook event; always exits 0 so a
//! missing runtime never blocks the user's session. When the runtime is
//! unreachable the event is spooled locally and replayed later as a gap.

use super::{connect, profile};
use crate::client::{default_home, Client};
use crate::render::render_packet;
use crate::time::{fmt_time, Clock};
use serde_json::{json, Value};
use std::io::{Read, Write};

fn emit(event: &str, text: &str) {
    let out = json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}});
    let mut so = std::io::stdout().lock();
    let _ = so.write_all(out.to_string().as_bytes());
    let _ = so.write_all(b"\n");
}

/// Ask Claude to continue once before stopping (Stop / SubagentStop decision control).
fn block(reason: &str) {
    let out = json!({"decision": "block", "reason": reason});
    let mut so = std::io::stdout().lock();
    let _ = so.write_all(out.to_string().as_bytes());
    let _ = so.write_all(b"\n");
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty())
}

/// RCP lifecycle event for a Claude prompt. A prompt that starts with "handoff"
/// (optionally "/handoff" or "[handoff]") is a handoff boundary; others are turns.
fn prompt_event(prompt: &str) -> &'static str {
    let p = prompt.trim_start().to_ascii_lowercase();
    let p = p.trim_start_matches(['/', '[']);
    if p.starts_with("handoff") { "handoff" } else { "turn" }
}

pub fn run() {
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let input: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let event = s(&input, "hook_event_name").unwrap_or("").to_string();
    match connect() {
        Ok(mut c) => {
            replay_spool(&mut c);
            if let Err(e) = handle(&mut c, &event, &input) {
                eprintln!("{}: {event}: {e}", profile().bin);
            }
        }
        Err(e) => {
            spool(&input, &event, &e.to_string());
            if event == "SessionStart" || event == "SubagentStart" {
                emit(&event, &format!(
                    "<rcp-memory status=\"unavailable\">The RCP runtime was unreachable at {} ({e}). Standing instructions, commitments and checkpoints were NOT restored. Do not assume there are none; tell the user if it matters.</rcp-memory>",
                    fmt_time(Clock::System.now_ms())
                ));
            }
        }
    }
}

type Res = Result<(), Box<dyn std::error::Error>>;

fn session_for(c: &mut Client, input: &Value) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let Some(ext) = s(input, "session_id") else { return Ok(None) };
    let r = c.call("sessions/register", json!({"client": profile().client, "external_id": ext, "cwd": s(input, "cwd")}))?;
    Ok(Some(r["session"].clone()))
}

fn record(c: &mut Client, session_id: Option<&str>, kind: &str, gap: bool, detail: Value) {
    let _ = c.call("events/record", json!({"session_id": session_id, "client": profile().client, "kind": kind, "gap": gap, "detail": detail}));
}

fn handle(c: &mut Client, event: &str, input: &Value) -> Res {
    match event {
        "SessionStart" => {
            let Some(ext) = s(input, "session_id") else { return Ok(()) };
            let source = s(input, "source").unwrap_or("startup");
            let mut params = json!({"client": profile().client, "external_id": ext, "cwd": s(input, "cwd")});
            if source == "startup" {
                if let Ok(r) = std::env::var("RCP_HANDOFF_REF") {
                    params["handoff_ref"] = json!(r);
                }
            }
            let reg = c.call("sessions/register", params)?;
            let sess = &reg["session"];
            let sid = sess["id"].as_str().unwrap_or("");
            if !sess["bound"].as_bool().unwrap_or(false) {
                return Ok(()); // no explicit binding or lineage: inject nothing
            }
            record(c, Some(sid), &profile().kind("SessionStart"), false, json!({"source": source}));
            // Demo isolation knob: e.g. RCP_CLAUDE_SILENT_SOURCES=resume (RCP_CODEX_… for Codex) proves a marker
            // reached the model through the compact packet and not the resume packet.
            if profile().env("SILENT_SOURCES").ok_or(()).is_ok_and(|v| v.split(',').any(|x| x.trim() == source)) {
                return Ok(());
            }
            let ev = match source {
                "resume" => "session.resume",
                "compact" => "session.compact",
                "clear" => "session.clear",
                _ => "session.start",
            };
            let r = c.call("context/recall", json!({"session_id": sid, "event": ev, "record_presentation": true}))?;
            emit("SessionStart", &render_packet(&r["packet"], Some(&profile().bridge_cmd())));
        }
        "UserPromptSubmit" => {
            let Some(sess) = session_for(c, input)? else { return Ok(()) };
            if !sess["bound"].as_bool().unwrap_or(false) {
                return Ok(());
            }
            let sid = sess["id"].as_str().unwrap_or("");
            let ev = prompt_event(s(input, "prompt").unwrap_or(""));
            record(c, Some(sid), "turn", false, json!({"event": ev}));
            if ev == "turn" && profile().env("TURN_DELTA").as_deref() == Some("0") {
                return Ok(());
            }
            // Ordinary turns only get a packet when the applicable rules changed.
            let mode = if ev == "turn" { "delta" } else { "full" };
            let r = c.call("context/recall", json!({"session_id": sid, "event": ev, "record_presentation": true, "mode": mode}))?;
            if !r["unchanged"].as_bool().unwrap_or(false) {
                emit("UserPromptSubmit", &render_packet(&r["packet"], Some(&profile().bridge_cmd())));
            }
        }
        "SubagentStart" => {
            let parent_ext = s(input, "session_id");
            let agent_id = s(input, "agent_id");
            let (Some(parent_ext), Some(agent_id)) = (parent_ext, agent_id) else {
                record(c, None, "subagent_without_lineage", true, json!({"detail": "SubagentStart without session_id/agent_id; child left unlinked"}));
                return Ok(());
            };
            let parent = c.call("sessions/lookup", json!({"client": profile().client, "external_id": parent_ext}))?;
            let Some(pid) = parent["session"]["id"].as_str().map(String::from) else {
                // Parent never registered (adapter missing at its start): we cannot establish lineage.
                return Ok(());
            };
            if !parent["session"]["bound"].as_bool().unwrap_or(false) {
                return Ok(());
            }
            let child = c.call(
                "sessions/linkChild",
                json!({"parent_session_id": pid, "client": profile().client, "external_id": agent_id,
                       "agent_type": s(input, "agent_type"), "lineage_source": format!("{}:SubagentStart", profile().client)}),
            )?;
            let cid = child["session"]["id"].as_str().unwrap_or("").to_string();
            record(c, Some(&cid), &profile().kind("SubagentStart"), false, json!({"agent_type": s(input, "agent_type")}));
            let r = c.call("context/recall", json!({"session_id": cid, "event": "subagent.start", "record_presentation": true}))?;
            emit("SubagentStart", &render_packet(&r["packet"], Some(&profile().bridge_cmd())));
        }
        "SubagentStop" => {
            let Some(agent_id) = s(input, "agent_id") else { return Ok(()) };
            let child = c.call("sessions/lookup", json!({"client": profile().client, "external_id": agent_id}))?;
            let Some(cid) = child["session"]["id"].as_str().map(String::from) else { return Ok(()) };
            if !child["session"]["bound"].as_bool().unwrap_or(false) {
                return Ok(());
            }
            // Observed fact only. We never parse the child's final message into decisions.
            record(c, Some(&cid), &profile().kind("SubagentStop"), false, json!({"agent_type": s(input, "agent_type")}));
            let g = c.call("sessions/get", json!({"session_id": cid}))?;
            if g["session"]["checkpoint_count"].as_i64() == Some(0) {
                let already_nudged = input.get("stop_hook_active").and_then(Value::as_bool).unwrap_or(false);
                if !already_nudged && profile().env("CHILD_NUDGE").as_deref() != Some("0") {
                    // Ask once, at the moment it matters, instead of the user prompting for it.
                    record(c, Some(&cid), "nudge.checkpoint", false, json!({"at": "SubagentStop"}));
                    block(&format!(
                        "RCP: before you finish, record what you did under your own RCP session id {cid}: run `{} checkpoint --session {cid} --goal \"...\" --decision \"...\" --why \"...\" --verified \"...\" --unverified \"...\" --next \"...\"` (omit what you do not know), then finish.",
                        profile().bridge_cmd()
                    ));
                    return Ok(());
                }
                let parent = g["session"]["parent_id"].as_str().map(String::from);
                record(c, parent.as_deref(), "child_finished_without_checkpoint", true,
                    json!(format!("delegated session {cid} ({}) stopped without recording a checkpoint; its decisions and reasons are unknown", s(input, "agent_type").unwrap_or("?"))));
            }
        }
        "PreCompact" | "PostCompact" | "SessionEnd" => {
            let Some(sess) = session_for(c, input)? else { return Ok(()) };
            if sess["bound"].as_bool().unwrap_or(false) {
                let mut d = json!({});
                for k in ["trigger", "reason"] {
                    if let Some(v) = s(input, k) {
                        d[k] = json!(v);
                    }
                }
                if let Some(sum) = s(input, "compact_summary") {
                    d["compact_summary_chars"] = json!(sum.len());
                }
                record(c, sess["id"].as_str(), &profile().kind(event), false, d);
            }
        }
        "Stop" => {
            // Opportunistic: deliver pending checkpoints if this project opted in to a sink.
            let Some(sess) = session_for(c, input)? else { return Ok(()) };
            let Some(pid) = sess["project_id"].as_str() else { return Ok(()) };
            let _ = c.call("sync/flush", json!({"project_id": pid}));
            let every: i64 = profile().env("NUDGE_TURNS").and_then(|v| v.parse().ok()).unwrap_or(3);
            let active = input.get("stop_hook_active").and_then(Value::as_bool).unwrap_or(false);
            if every > 0 && !active {
                let sid = sess["id"].as_str().unwrap_or("");
                let g = c.call("sessions/get", json!({"session_id": sid}))?;
                let turns = g["session"]["turns_since_checkpoint"].as_i64().unwrap_or(0);
                if turns >= every {
                    record(c, Some(sid), "nudge.checkpoint", false, json!({"at": "Stop", "turns_since_checkpoint": turns}));
                    block(&format!(
                        "RCP: {turns} turns since this session last saved a checkpoint. If the work state changed, run `{} checkpoint --session {sid} ...` with what you actually know (goal, decisions with why, tried with why ruled out, verified, unverified, next); if nothing changed, just stop.",
                        profile().bridge_cmd()
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn spool(input: &Value, event: &str, err: &str) {
    let dir = default_home().join("spool").join(profile().client);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let now = Clock::System.now_ms();
    let rec = json!({"occurred_at": fmt_time(now), "hook_event_name": event, "external_session_id": s(input, "session_id"),
                     "agent_id": s(input, "agent_id"), "cwd": s(input, "cwd"), "error": err});
    let name = format!("{now}-{}.json", crate::ids::new_id("ev"));
    let _ = std::fs::write(dir.join(name), rec.to_string());
}

/// Turn spooled "adapter could not reach the runtime" records into gap events.
fn replay_spool(c: &mut Client) {
    let dir = default_home().join("spool").join(profile().client);
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    for f in files {
        let Ok(txt) = std::fs::read_to_string(&f) else { continue };
        let Ok(rec) = serde_json::from_str::<Value>(&txt) else {
            let _ = std::fs::remove_file(&f);
            continue;
        };
        let mut sid = None;
        if let Some(ext) = rec["external_session_id"].as_str() {
            if let Ok(r) = c.call("sessions/register", json!({"client": profile().client, "external_id": ext, "cwd": rec["cwd"]})) {
                sid = r["session"]["id"].as_str().map(String::from);
            }
        }
        let mut p = json!({"client": profile().client, "kind": "adapter_unavailable", "gap": true, "occurred_at": rec["occurred_at"],
                           "detail": format!("runtime unreachable during {}; nothing was restored or recorded for that event", rec["hook_event_name"].as_str().unwrap_or("?"))});
        if sid.is_some() {
            p["session_id"] = json!(sid);
        } else if let Some(cwd) = rec["cwd"].as_str() {
            if let Ok(r) = c.call("projects/resolve", json!({"path": cwd})) {
                p["project_id"] = r["project"]["id"].clone();
            }
        }
        if c.call("events/record", p).is_ok() {
            let _ = std::fs::remove_file(&f);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn handoff_detection() {
        assert_eq!(super::prompt_event("handoff: wrap up"), "handoff");
        assert_eq!(super::prompt_event("  /handoff"), "handoff");
        assert_eq!(super::prompt_event("[HANDOFF] now"), "handoff");
        assert_eq!(super::prompt_event("please fix the handoff code"), "turn");
    }
}
