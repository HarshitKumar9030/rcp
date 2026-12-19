//! Codex adapter, driven with hook payloads in the exact shape captured from
//! Codex CLI 0.167.0 (see demo/codex/run.sh for the live run), plus the
//! cross-agent case: what Claude Code recorded, Codex receives, and back.

mod common;
use common::*;
use serde_json::{json, Value};
use std::path::Path;

fn cx_start(h: &H, sid: &str, cwd: &Path, source: &str) -> Option<String> {
    h.hook_bin(CODEX, json!({"hook_event_name": "SessionStart", "session_id": sid, "cwd": cwd, "source": source,
        "model": "gpt-5", "permission_mode": "default", "transcript_path": "/tmp/rollout.jsonl"}), &[])
}
fn cx(h: &H, v: Value) -> Option<String> {
    h.hook_bin(CODEX, v, &[])
}

#[test]
fn codex_session_gets_rules_at_startup_and_after_auto_compaction() {
    let mut h = H::new();
    let ws = h.ws("repo");
    let pid = h.bind(&ws);
    let m = marker("CODEX-RULE");
    h.remember(&pid, &format!("Keep track of failed approaches. {m}"), json!({}));
    let first = cx_start(&h, "019b-codex-1", &ws, "startup").expect("packet");
    assert!(first.contains(&m) && first.contains("rcp-codex") && first.contains("checkpoint --session"), "{first}");
    let sid = sid_of(&first);
    // Codex fires PreCompact(auto) → PostCompact → SessionStart(compact) on auto-compaction.
    cx(&h, json!({"hook_event_name": "PreCompact", "session_id": "019b-codex-1", "cwd": ws, "trigger": "auto", "turn_id": "t1"}));
    h.restart();
    let after = cx_start(&h, "019b-codex-1", &ws, "compact").expect("packet after compaction");
    assert!(after.contains(&m) && after.contains("event=\"session.compact\""));
    assert_eq!(sid_of(&after), sid);
    let s = h.rcp_session("codex", "019b-codex-1");
    assert_eq!(s["client"], "codex");
    let ev = h.bridge().call("events/list", json!({"session_id": sid})).unwrap();
    let kinds: Vec<&str> = ev["events"].as_array().unwrap().iter().filter_map(|e| e["kind"].as_str()).collect();
    assert!(kinds.contains(&"codex.PreCompact") && kinds.contains(&"codex.SessionStart"), "{kinds:?}");
}

#[test]
fn claude_and_codex_share_rules_and_checkpoints_both_ways() {
    let h = H::new();
    let ws = h.ws("repo");
    let pid = h.bind(&ws);
    let rule = marker("SHARED-RULE");
    h.remember(&pid, &rule, json!({}));

    // Claude Code session records a checkpoint through its bridge.
    let c_sid = sid_of(&h.session_start("claude-A", &ws, "startup").unwrap());
    let goal_c = marker("FROM-CLAUDE");
    let (ok, out) = h.bridge_cmd(HOOK, &ws, &["checkpoint", "--session", &c_sid, "--goal", &goal_c, "--tried", "regex parser", "--why-ruled-out", "nested quotes"]);
    assert!(ok, "{out}");

    // A Codex session in the same project receives the rule and Claude's checkpoint.
    let cx_pkt = cx_start(&h, "codex-B", &ws, "startup").unwrap();
    assert!(cx_pkt.contains(&rule) && cx_pkt.contains(&goal_c), "{cx_pkt}");
    assert!(cx_pkt.contains("nested quotes") && cx_pkt.contains("from another session"));
    let x_sid = sid_of(&cx_pkt);
    assert_ne!(x_sid, c_sid);

    // Codex writes back through its own bridge; a fresh Claude session sees it.
    let goal_x = marker("FROM-CODEX");
    let (ok, out) = h.bridge_cmd(CODEX, &ws, &["checkpoint", "--session", &x_sid, "--goal", &goal_x, "--unverified", "windows build"]);
    assert!(ok && out.contains("saved locally"), "{out}");
    let back = h.session_start("claude-C", &ws, "startup").unwrap();
    assert!(back.contains(&goal_x) && back.contains("windows build") && !back.contains(&goal_c), "latest checkpoint wins: {back}");
    // Provenance: the checkpoint is attributed to the Codex session that wrote it.
    let l = h.bridge().call("checkpoints/list", json!({"project_id": pid})).unwrap();
    assert_eq!(l["checkpoints"][0]["session_id"], x_sid.as_str());
    assert_eq!(h.bridge().call("sessions/get", json!({"session_id": x_sid})).unwrap()["session"]["client"], "codex");
}

#[test]
fn codex_subagents_are_scoped_linked_and_nudged() {
    let h = H::new();
    let ws = h.ws("repo");
    let pid = h.bind(&ws);
    let all = marker("ALL");
    let worker = marker("DEFAULT-AGENT");
    let lead_only = marker("LEAD");
    h.remember(&pid, &all, json!({}));
    h.remember(&pid, &worker, json!({"audience": "delegated", "agent_type": "default"}));
    h.remember(&pid, &lead_only, json!({"audience": "main"}));
    let lead = sid_of(&cx_start(&h, "codex-lead", &ws, "startup").unwrap());
    // Codex: subagent hooks carry the parent's session_id plus agent_id/agent_type.
    let kid = cx(&h, json!({"hook_event_name": "SubagentStart", "session_id": "codex-lead", "cwd": ws, "turn_id": "t1",
        "agent_id": "019b-agent-1", "agent_type": "default", "permission_mode": "default", "model": "gpt-5"})).expect("child packet");
    assert!(kid.contains(&all) && kid.contains(&worker) && !kid.contains(&lead_only), "{kid}");
    let kid_sid = sid_of(&kid);
    let s = h.bridge().call("sessions/get", json!({"session_id": kid_sid})).unwrap();
    assert_eq!(s["session"]["parent_id"], lead.as_str());
    assert_eq!(s["session"]["lineage_source"], "codex:SubagentStart");
    let stop = json!({"hook_event_name": "SubagentStop", "session_id": "codex-lead", "cwd": ws, "turn_id": "t1",
        "agent_id": "019b-agent-1", "agent_type": "default", "stop_hook_active": false, "last_assistant_message": "done"});
    let nudge = cx(&h, stop.clone()).unwrap();
    assert!(nudge.starts_with("BLOCK:") && nudge.contains("rcp-codex") && nudge.contains(&kid_sid), "{nudge}");
    let (ok, _) = h.bridge_cmd(CODEX, &ws, &["checkpoint", "--session", &kid_sid, "--goal", "counted lines"]);
    assert!(ok);
    assert_eq!(cx(&h, stop), None, "no nudge once the child checkpointed");
}

#[test]
fn codex_never_links_into_another_clients_session() {
    let h = H::new();
    let ws = h.ws("repo");
    let pid = h.bind(&ws);
    let m = marker("RULE");
    h.remember(&pid, &m, json!({}));
    // A Claude session with id X exists; a Codex SubagentStart naming parent X must not link to it.
    h.session_start("shared-id-X", &ws, "startup").unwrap();
    let r = cx(&h, json!({"hook_event_name": "SubagentStart", "session_id": "shared-id-X", "cwd": ws, "agent_id": "a1", "agent_type": "default"}));
    assert_eq!(r, None, "lineage is per client; nothing is guessed");
    // Unbound folder: nothing for Codex either.
    let other = h.ws("other/repo");
    assert_eq!(cx_start(&h, "codex-elsewhere", &other, "startup"), None);
}

#[test]
fn codex_outage_is_spooled_per_client_and_replayed() {
    let mut h = H::new();
    let ws = h.ws("repo");
    let pid = h.bind(&ws);
    h.remember(&pid, "r", json!({}));
    cx_start(&h, "cx", &ws, "startup").unwrap();
    h.stop();
    let warn = cx_start(&h, "cx", &ws, "compact").unwrap();
    assert!(warn.contains("NOT restored"));
    assert!(h.home.join("spool/codex").read_dir().unwrap().count() == 1);
    h.start();
    let pkt = cx_start(&h, "cx", &ws, "resume").unwrap();
    assert!(pkt.contains("adapter_unavailable"), "{pkt}");
    assert_eq!(h.home.join("spool/codex").read_dir().unwrap().count(), 0);
}

