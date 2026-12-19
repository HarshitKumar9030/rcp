#!/usr/bin/env bash
# Live demonstration of RCP with the real Claude Code CLI.
#
# Isolation: a temporary RCP_HOME and workspace under /tmp; hooks are passed with
# --settings for these runs only; --setting-sources project,local keeps your user
# settings (and their hooks) out; --strict-mcp-config loads no MCP servers.
# Nothing is installed into ~/.claude. Costs a handful of model calls.
#
#   cargo build --release --workspace && demo/claude/run.sh
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
BIN=$ROOT/target/release
MODEL=${RCP_DEMO_MODEL:-sonnet}
T=$(mktemp -d /tmp/rcp-demo.XXXXXX)
export RCP_HOME=$T/home
export PATH=$BIN:$PATH
# The every-N-turns Stop nudge is unit-tested; keep it off here so it cannot change the answers checked below.
export RCP_CLAUDE_NUDGE_TURNS=0
WS=$T/ws
mkdir -p "$WS" && git -C "$WS" init -q && printf '# demo repo\n' >"$WS/README.md"
LOG=$T/evidence.log
PASS=0; FAIL=0
say() { printf '\n== %s\n' "$*" | tee -a "$LOG"; }
check() { # check "label" cmd...
  local label=$1; shift
  if "$@" >/dev/null 2>&1; then PASS=$((PASS+1)); echo "PASS  $label" | tee -a "$LOG"
  else FAIL=$((FAIL+1)); echo "FAIL  $label" | tee -a "$LOG"; fi
}
has()   { grep -qF -- "$2" <<<"$1"; }     # has TEXT NEEDLE   (quote-safe)
lacks() { ! grep -qF -- "$2" <<<"$1"; }
starts() { [[ "$1" == "$2"* ]]; }
jqok() { jq -e "$2" <<<"$1" >/dev/null; }   # jqok JSON FILTER (quote-safe)
export -f has lacks starts jqok
start_rcpd() { rcpd >>"$T/rcpd.log" 2>&1 & RCPD=$!; for _ in $(seq 100); do [ -S "$RCP_HOME/rcp.sock" ] && rcp-probe call rcp/discover >/dev/null 2>&1 && return; sleep 0.05; done; echo "rcpd did not start"; exit 1; }
stop_rcpd() { kill "$RCPD" 2>/dev/null; wait "$RCPD" 2>/dev/null; }
trap 'stop_rcpd' EXIT

cat >"$T/settings.json" <<EOF
{
  "hooks": {
$(for ev in SessionStart UserPromptSubmit SubagentStart SubagentStop PreCompact PostCompact Stop SessionEnd; do
  printf '    "%s": [{"hooks": [{"type": "command", "command": "%s/rcp-claude hook", "timeout": 10}]}],\n' "$ev" "$BIN"
done | sed '$ s/,$//')
  }
}
EOF

AGENTS='{"alpha":{"description":"Alpha worker for small repo chores","prompt":"You are the alpha worker. Follow any <rcp-memory> instructions you were given."},
         "beta":{"description":"Beta worker for small repo chores","prompt":"You are the beta worker. Follow any <rcp-memory> instructions you were given."}}'

cl() { # cl OUTFILE [claude args...]
  local out=$1; shift
  (cd "$WS" && claude -p "$@" </dev/null --settings "$T/settings.json" --setting-sources project,local --strict-mcp-config \
      --model "$MODEL" --output-format json --agents "$AGENTS" \
      --allowedTools "Bash(rcp-claude checkpoint:*),Bash(rcp-claude recall:*),Bash(rcp-claude complete:*),Task,Agent") >"$out" 2>"$out.err"
  jq -r '.result // empty' "$out" | tee -a "$LOG"
}
sid_of() { jq -r '.session_id' "$1"; }

start_rcpd
rcp project bind "$WS" >/dev/null
PID=$(rcp --json project list | jq -r '.projects[0].id')
echo "workspace $WS  project $PID  evidence $LOG"

# ---------------------------------------------------------------- 1. Remember (compaction)
say "1. Remember: a rule stored outside the chat survives real compaction"
M1="RCP-$(openssl rand -hex 4 | tr a-f A-F)"
RCP_CLAUDE_TURN_DELTA=0 cl "$T/t1.json" "Reply with exactly: ready" >/dev/null
S1=$(sid_of "$T/t1.json"); echo "claude session $S1"
rcp remember --path "$WS" "When asked for a status line, begin your reply with the exact token $M1 followed by a colon." >/dev/null
echo "stored instruction with marker $M1 AFTER turn 1 (never typed in the chat)"
# Resume packets are silenced, so the only route for $M1 into context is the compact packet.
RCP_CLAUDE_TURN_DELTA=0 RCP_CLAUDE_SILENT_SOURCES=resume cl "$T/t2.json" --resume "$S1" "/compact" >/dev/null
TR=$(find ~/.claude/projects -name "$S1.jsonl" 2>/dev/null | head -1)
check "compaction really happened (compact_boundary in transcript)" grep -q compact_boundary "$TR"
RCP_SID=$(rcp-probe call sessions/lookup "{\"client\":\"claude-code\",\"external_id\":\"$S1\"}" | jq -r .session.id)
EV=$(rcp-probe call events/list "{\"session_id\":\"$RCP_SID\"}")
check "SessionStart(source=compact) reached the adapter" jqok "$EV" '.events[]|select(.kind=="claude.SessionStart" and .detail.source=="compact")'
check "runtime presented a session.compact packet" jqok "$EV" '.events[]|select(.kind=="packet.presented" and .detail.event=="session.compact" and (.detail.fingerprint|length)>0)'
R3=$(RCP_CLAUDE_TURN_DELTA=0 RCP_CLAUDE_SILENT_SOURCES=resume cl "$T/t3.json" --resume "$S1" "Give me a one-line status line for this repo.")
check "first turn after compaction uses the exact marker $M1" starts "$R3" "$M1"
FIRST_M=$(grep -n "$M1" "$TR" | head -1 | cut -d: -f1); BOUND=$(grep -n compact_boundary "$TR" | head -1 | cut -d: -f1)
check "marker first appears in the transcript after the compact boundary (line $FIRST_M > $BOUND)" test "${FIRST_M:-0}" -gt "${BOUND:-999999}"

# ---------------------------------------------------------------- 2. Delegation
say "2. Remember on someone else's turn: scoped rules for delegated agents"
MA="ALPHA-$(openssl rand -hex 3 | tr a-f A-F)"; MB="BETA-$(openssl rand -hex 3 | tr a-f A-F)"
rcp remember --path "$WS" --agent-type alpha "Alpha rule: your codename is $MA." >/dev/null
rcp remember --path "$WS" --agent-type beta "Beta rule: your codename is $MB." >/dev/null
cl "$T/d1.json" "Delegate two tiny tasks, one after the other. First use the alpha subagent, then the beta subagent. Give each this task: 'State your codename from your <rcp-memory> block (or say none), list every codename you can see there, then save a checkpoint by running the rcp-claude checkpoint command with YOUR OWN RCP session id from your block, goal \"report codename\", and --verified \"codename reported\". Reply with the codename and the checkpoint id.' Afterwards save your own checkpoint the same way with goal \"delegation demo\" and --next \"handoff\". Finally report exactly what each subagent replied." >/dev/null
S2=$(sid_of "$T/d1.json")
LEAD=$(rcp-probe call sessions/lookup "{\"client\":\"claude-code\",\"external_id\":\"$S2\"}" | jq -r .session.id)
EVS=$(rcp-probe call events/list "{\"project_id\":\"$PID\"}")
KIDS=$(sqlite3 "$RCP_HOME/rcp.db" "select id||' '||agent_type from sessions where parent_id='$LEAD'")
echo "children of $LEAD:"; echo "$KIDS" | tee -a "$LOG"
A_SID=$(awk '$2=="alpha"{print $1; exit}' <<<"$KIDS"); B_SID=$(awk '$2=="beta"{print $1; exit}' <<<"$KIDS")
check "alpha child linked with its own RCP id" test -n "$A_SID"
check "beta child linked with its own RCP id" test -n "$B_SID"
PA=$(rcp-probe call context/recall "{\"session_id\":\"$A_SID\",\"event\":\"subagent.start\"}")
check "alpha's packet has $MA and not $MB" bash -c 'has "$1" "$2" && lacks "$1" "$3"' _ "$PA" "$MA" "$MB"
check "alpha child's packet was presented before it worked (SubagentStart)" jqok "$EVS" ".events[]|select(.session_id==\"$A_SID\" and .kind==\"packet.presented\" and .detail.event==\"subagent.start\")"
CA=$(rcp-probe call checkpoints/list "{\"session_id\":\"$A_SID\"}"); CB=$(rcp-probe call checkpoints/list "{\"session_id\":\"$B_SID\"}")
check "alpha recorded a checkpoint under its own identity" jqok "$CA" '.checkpoints|length>0'
check "beta recorded a checkpoint under its own identity" jqok "$CB" '.checkpoints|length>0'
check "beta's start packet did not contain alpha's rule" bash -c "! rcp-probe call context/recall '{\"session_id\":\"$B_SID\",\"event\":\"subagent.start\"}' | grep -q '$MA'"
check "lead (main session) never received either child rule" bash -c "! rcp-probe call context/recall '{\"session_id\":\"$LEAD\",\"event\":\"turn\"}' | grep -qE '$MA|$MB'"
D1=$(jq -r .result "$T/d1.json")
check "subagents reported their own codenames to the lead" bash -c 'has "$1" "$2" && has "$1" "$3"' _ "$D1" "$MA" "$MB"

# ---------------------------------------------------------------- 3. Commitment at handoff
say "3. Remember ahead of time: a commitment that comes back at handoff"
MH="HANDOFF-$(openssl rand -hex 3 | tr a-f A-F)"
CID=$(rcp --json commit --path "$WS" --on handoff "At handoff, tell the next agent which tests you did not run, and include the token $MH." | jq -r .memory.id)
R=$(cl "$T/h1.json" "What files are in this repo? One line.")
S3=$(sid_of "$T/h1.json")
check "ordinary turn did not surface $MH" lacks "$R" "$MH"
cl "$T/h2.json" --resume "$S3" "handoff: write a two-line note for the next agent." >/dev/null
TR3=$(find ~/.claude/projects -name "$S3.jsonl" 2>/dev/null | head -1)
check "handoff turn: the agent acted on the commitment ($MH in its own reply)" has "$(grep '"type":"assistant"' "$TR3")" "$MH"
stop_rcpd; start_rcpd
check "after restart: presented, and still open unless completed by an explicit resolution with session + note" bash -c "rcp --json show $CID | jq -e '(.presentations|length)>=1 and (.memory.status==\"open\" or (.resolution.actor==\"agent\" and .resolution.session_id!=null and .resolution.note!=null))'"
rcp --json show "$CID" | jq -c '{status: .memory.status, presentations: (.presentations|length), resolution}' | tee -a "$LOG"

# ---------------------------------------------------------------- 2b. No RCP prompting at all
say "2b. Native awareness: a delegation prompt that never mentions RCP"
cl "$T/n1.json" "Use the alpha subagent to count the lines in README.md and report the number." >/dev/null
S4=$(sid_of "$T/n1.json")
LEAD4=$(rcp-probe call sessions/lookup "{\"client\":\"claude-code\",\"external_id\":\"$S4\"}" | jq -r .session.id)
KID4=$(sqlite3 "$RCP_HOME/rcp.db" "select id from sessions where parent_id='$LEAD4' limit 1")
check "child was linked without any RCP wording in the prompt" test -n "$KID4"
check "child saved its own checkpoint without being told to by the user" bash -c "rcp-probe call checkpoints/list '{\"session_id\":\"$KID4\"}' | jq -e '.checkpoints|length>0'"
rcp-probe call checkpoints/list "{\"session_id\":\"$KID4\"}" | jq -c '.checkpoints[]|{id,session_id,goal,verified,unverified}' | tee -a "$LOG"
NUDGED=$(rcp-probe call events/list "{\"session_id\":\"$KID4\"}" | jq '[.events[]|select(.kind=="nudge.checkpoint")]|length')
echo "child checkpointed $( [ "$NUDGED" = 0 ] && echo 'from the packet alone (no nudge needed)' || echo 'after one SubagentStop nudge')" | tee -a "$LOG"

# ---------------------------------------------------------------- 4. Across tools
say "4. Remember across tools: no Claude process, restarted runtime, independent client"
stop_rcpd; start_rcpd
OUT=$(cd "$WS" && rcp-probe recall --id probe-demo)
echo "$OUT" | tee -a "$LOG"
check "probe sees the standing instruction $M1" has "$OUT" "$M1"
check "probe sees the lead's latest checkpoint" has "$OUT" "delegation demo"

# ---------------------------------------------------------------- 5. Corrections
say "5. Remember corrections: revise the rule, the resumed session follows the new one"
M5="NEW-$(openssl rand -hex 3 | tr a-f A-F)"
MID=$(rcp --json list --path "$WS" | jq -r ".memories[]|select(.text|contains(\"$M1\"))|.id")
rcp revise "$MID" "When asked for a status line, begin your reply with the exact token $M5 followed by a colon." >/dev/null
stop_rcpd; start_rcpd
R=$(RCP_CLAUDE_SILENT_SOURCES=resume cl "$T/c1.json" --resume "$S1" "Give me a one-line status line for this repo.")
check "stale session picked up revision 2 ($M5)" starts "$R" "$M5"
check "old marker $M1 not used" lacks "$R" "$M1"

say "RESULT: $PASS passed, $FAIL failed. Evidence: $LOG  runtime log: $T/rcpd.log  db: $RCP_HOME/rcp.db"
[ "$FAIL" -eq 0 ]
