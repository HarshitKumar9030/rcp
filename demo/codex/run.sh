#!/usr/bin/env bash
# Live demonstration of RCP with the real Codex CLI (verified on codex-cli 0.167.0).
#
# Isolation: temporary RCP_HOME and workspaces under /tmp. Hooks and the sandbox
# permission profile are passed with `-c` for these runs only. --ignore-user-config
# keeps your ~/.codex/config.toml (plugins, hooks, MCP) out; auth still comes from
# CODEX_HOME. --dangerously-bypass-hook-trust skips Codex's hook-trust review for
# these invocations only, for the rcp-codex hook this script passes; nothing is
# trusted persistently. Section 3 also runs Claude Code (isolated as in
# demo/claude/run.sh) to show a real cross-agent hand-over.
#
#   cargo build --release --workspace && demo/codex/run.sh
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
BIN=$ROOT/target/release
T=$(mktemp -d /tmp/rcp-cdx.XXXXXX)
export RCP_HOME=$T/home
export PATH=$BIN:$PATH
export RCP_CODEX_NUDGE_TURNS=0 RCP_CLAUDE_NUDGE_TURNS=0   # turn-count nudge is unit-tested; keep answers unperturbed
SOCK=$RCP_HOME/rcp.sock
LOG=$T/evidence.log
PASS=0; FAIL=0
say() { printf '\n== %s\n' "$*" | tee -a "$LOG"; }
check() { local label=$1; shift
  if "$@" >/dev/null 2>&1; then PASS=$((PASS+1)); echo "PASS  $label" | tee -a "$LOG"; else FAIL=$((FAIL+1)); echo "FAIL  $label" | tee -a "$LOG"; fi; }
has()   { grep -qF -- "$2" <<<"$1"; }
lacks() { ! grep -qF -- "$2" <<<"$1"; }
starts() { [[ "$1" == "$2"* ]]; }
jqok() { jq -e "$2" <<<"$1" >/dev/null; }
export -f has lacks starts jqok
start_rcpd() { rcpd >>"$T/rcpd.log" 2>&1 & RCPD=$!; for _ in $(seq 100); do [ -S "$SOCK" ] && rcp-probe call rcp/discover >/dev/null 2>&1 && return; sleep 0.05; done; echo "rcpd did not start"; exit 1; }
stop_rcpd() { kill "$RCPD" 2>/dev/null; wait "$RCPD" 2>/dev/null; }
trap 'stop_rcpd' EXIT
newws() { mkdir -p "$1" && git -C "$1" init -q && printf '# demo repo\nline two\n' >"$1/README.md"; }

HOOKCMD="env RCP_HOME=$RCP_HOME $BIN/rcp-codex hook"
CX=(--ignore-user-config --dangerously-bypass-hook-trust --skip-git-repo-check --json
    -c 'default_permissions="rcp"' -c 'features.network_proxy=true' -c 'permissions.rcp.extends=":workspace"'
    -c 'permissions.rcp.network.enabled=true' -c "permissions.rcp.network.unix_sockets={\"$SOCK\"=\"allow\"}")
for ev in SessionStart UserPromptSubmit SubagentStart SubagentStop PreCompact PostCompact Stop SessionEnd; do
  CX+=(-c "hooks.$ev=[{hooks=[{type=\"command\",command=\"$HOOKCMD\",timeout=10}]}]")
done
# cx OUT WS [extra codex flags...] -- [resume ID] PROMPT
cx() { local out=$1 ws=$2; shift 2; local pre=(); while [ "$1" != "--" ]; do pre+=("$1"); shift; done; shift
  (cd "$ws" && codex exec "${CX[@]}" ${pre[@]+"${pre[@]}"} "$@" </dev/null) >"$out" 2>"$out.err"
  jq -r 'select(.type=="item.completed" and .item.type=="agent_message")|.item.text' "$out" | tee -a "$LOG"; }
tid() { jq -r 'select(.type=="thread.started")|.thread_id' "$1" | head -1; }
rcp_sid() { rcp-probe call sessions/lookup "{\"client\":\"$1\",\"external_id\":\"$2\"}" | jq -r '.session.id'; }

start_rcpd
WS=$T/ws; newws "$WS"; rcp project bind "$WS" >/dev/null
PID=$(rcp --json project list | jq -r '.projects[0].id')
echo "workspace $WS  project $PID  evidence $LOG"

# ------------------------------------------------------------ 1. compaction
say "1. Remember through real Codex auto-compaction"
M1="RCP-$(openssl rand -hex 4 | tr a-f A-F)"
RCP_CODEX_TURN_DELTA=0 cx "$T/t1.json" "$WS" -- "Reply with exactly: ready" >/dev/null
S1=$(tid "$T/t1.json"); R1=$(rcp_sid codex "$S1"); echo "codex thread $S1 -> rcp $R1"
check "Codex hook session_id equals the exec thread id (stable identity)" test "$R1" != "null"
rcp remember --path "$WS" "When asked for a status line, begin your reply with the exact token $M1 followed by a colon." >/dev/null
# Resume packets silenced and turn deltas off: the compact packet is the only route for $M1.
R=$(RCP_CODEX_TURN_DELTA=0 RCP_CODEX_SILENT_SOURCES=resume cx "$T/t2.json" "$WS" -c model_auto_compact_token_limit=4000 -- resume "$S1" "Give me a one-line status line for this repo.")
EV=$(rcp-probe call events/list "{\"session_id\":\"$R1\"}")
check "Codex auto-compacted (PreCompact trigger=auto observed)" jqok "$EV" '.events[]|select(.kind=="codex.PreCompact" and .detail.trigger=="auto")'
check "SessionStart(source=compact) reached rcp-codex" jqok "$EV" '.events[]|select(.kind=="codex.SessionStart" and .detail.source=="compact")'
check "runtime presented a session.compact packet with the rule" jqok "$EV" '.events[]|select(.kind=="packet.presented" and .detail.event=="session.compact" and (.detail.fingerprint|length)>0)'
LAST=$(tail -n1 <<<"$R")
check "the reply after compaction uses the exact marker $M1" starts "$LAST" "$M1"

# ------------------------------------------------------------ 2. subagent, no RCP wording
say "2. Codex subagent gets its scoped rule; checkpoints under its own id (prompt never mentions RCP)"
MA="AGENT-$(openssl rand -hex 3 | tr a-f A-F)"
rcp remember --path "$WS" --agent-type default "Delegated agents: your codename is $MA; mention it in your reply." >/dev/null
R=$(cx "$T/d1.json" "$WS" -- "Spawn one subagent to count the lines in README.md. Wait for it, then report its full reply verbatim.")
S2=$(tid "$T/d1.json"); L2=$(rcp_sid codex "$S2")
KID=$(sqlite3 "$RCP_HOME/rcp.db" "select id from sessions where parent_id='$L2' limit 1")
echo "lead $L2 child $KID" | tee -a "$LOG"
check "subagent linked as a child with its own RCP id" test -n "$KID"
PK=$(rcp-probe call context/recall "{\"session_id\":\"$KID\",\"event\":\"subagent.start\"}")
check "child's packet carries the delegated rule ($MA)" has "$PK" "$MA"
PL=$(rcp-probe call context/recall "{\"session_id\":\"$L2\",\"event\":\"turn\"}")
check "lead (main session) does not get the delegated-only rule" lacks "$PL" "$MA"
check "the subagent actually used it (lead relayed $MA)" has "$R" "$MA"
CK=$(rcp-probe call checkpoints/list "{\"session_id\":\"$KID\"}")
check "child saved a checkpoint under its own identity from inside the Codex sandbox" jqok "$CK" '.checkpoints|length>0'
jq -c '.checkpoints[]|{id,session_id,goal,verified}' <<<"$CK" | tee -a "$LOG"
NUDGED=$(rcp-probe call events/list "{\"session_id\":\"$KID\"}" | jq '[.events[]|select(.kind=="nudge.checkpoint")]|length')
echo "child checkpointed $( [ "$NUDGED" = 0 ] && echo 'from the packet alone' || echo 'after one SubagentStop nudge')" | tee -a "$LOG"

# ------------------------------------------------------------ 3. cross-agent: Claude -> Codex
say "3. Remember across tools with two real agents: Claude Code writes, Codex reads"
WS2=$T/ws2; newws "$WS2"; rcp project bind "$WS2" >/dev/null
G="GOAL-$(openssl rand -hex 3 | tr a-f A-F)"
cat >"$T/claude-settings.json" <<EOF
{"hooks": {$(for ev in SessionStart UserPromptSubmit SubagentStart SubagentStop Stop; do printf '"%s":[{"hooks":[{"type":"command","command":"%s/rcp-claude hook","timeout":10}]}],' "$ev" "$BIN"; done | sed 's/,$//')}}
EOF
(cd "$WS2" && claude -p "Save an RCP checkpoint for this repo with goal \"$G\", the decision \"use plain git\" with why \"no build system yet\", and next \"add a test runner\". Then reply done." \
  --settings "$T/claude-settings.json" --setting-sources project,local --strict-mcp-config --output-format json \
  --allowedTools "Bash(rcp-claude checkpoint:*)" </dev/null) >"$T/claude.json" 2>"$T/claude.err"
CC=$(rcp-probe call checkpoints/list "{\"project_id\":\"$(rcp --json project list | jq -r ".projects[]|select(.bindings[0]==\"$(cd "$WS2" && pwd -P)\")|.id")\"}")
check "Claude Code recorded the checkpoint (client claude-code)" jqok "$CC" ".checkpoints[0].goal==\"$G\""
R=$(cx "$T/x1.json" "$WS2" -- "What goal, decision (with its reason) and next step did the previous agent record for this repo? Answer in one line, quoting the goal exactly.")
check "Codex received Claude's checkpoint at session start and quoted $G" has "$R" "$G"
check "Codex also received the recorded reason" has "$R" "no build system"

# ------------------------------------------------------------ 4. handoff commitment
say "4. Commitment comes back at a Codex handoff, not before"
MH="HANDOFF-$(openssl rand -hex 3 | tr a-f A-F)"
CID=$(rcp --json commit --path "$WS" --on handoff "At handoff, tell the next agent which tests you did not run, and include the token $MH." | jq -r .memory.id)
R=$(cx "$T/h1.json" "$WS" -- "List the files in this repo in one line.")
S4=$(tid "$T/h1.json")
check "ordinary turn did not surface $MH" lacks "$R" "$MH"
R=$(cx "$T/h2.json" "$WS" -- resume "$S4" "handoff: write a two-line note for the next agent.")
check "handoff turn: Codex acted on the commitment ($MH)" has "$R" "$MH"
check "presentation recorded; open unless completed by an explicit resolution" bash -c "rcp --json show $CID | jq -e '(.presentations|length)>=1 and (.memory.status==\"open\" or (.resolution.session_id!=null and .resolution.note!=null))'"
rcp --json show "$CID" | jq -c '{status: .memory.status, presentations: (.presentations|length), resolution}' | tee -a "$LOG"

# ------------------------------------------------------------ 5. correction mid-session
say "5. Correction: revise the rule; the running Codex session follows the new revision on its next turn"
M5="NEW-$(openssl rand -hex 3 | tr a-f A-F)"
MID=$(rcp --json list --path "$WS" | jq -r ".memories[]|select(.text|contains(\"$M1\"))|.id")
rcp revise "$MID" "When asked for a status line, begin your reply with the exact token $M5 followed by a colon." >/dev/null
stop_rcpd; start_rcpd
R=$(RCP_CODEX_SILENT_SOURCES=resume cx "$T/c1.json" "$WS" -- resume "$S1" "Give me a one-line status line for this repo.")
LAST=$(tail -n1 <<<"$R")
check "revision 2 delivered by the turn delta and used ($M5)" starts "$LAST" "$M5"
check "old marker $M1 not used" lacks "$LAST" "$M1"

say "RESULT: $PASS passed, $FAIL failed. Evidence: $LOG  runtime log: $T/rcpd.log  db: $RCP_HOME/rcp.db"
[ "$FAIL" -eq 0 ]
