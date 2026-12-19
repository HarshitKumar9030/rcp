#!/usr/bin/env bash
# Latency of the paths a Claude session actually waits on, using release builds.
#   cargo build --release --workspace && scripts/bench.sh [iterations]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=$ROOT/target/release
N=${1:-200}
T=$(mktemp -d /tmp/rcp-bench.XXXXXX)
export RCP_HOME=$T/home
mkdir -p "$T/ws"
"$BIN/rcpd" >"$T/rcpd.log" 2>&1 & RCPD=$!
trap 'kill $RCPD 2>/dev/null; rm -rf "$T"' EXIT
for _ in $(seq 100); do [ -S "$RCP_HOME/rcp.sock" ] && break; sleep 0.02; done
"$BIN/rcp" project bind "$T/ws" >/dev/null
for i in $(seq 20); do "$BIN/rcp" remember --path "$T/ws" "rule $i: $(head -c 200 /dev/zero | tr '\0' x)" >/dev/null; done
"$BIN/rcp" commit --path "$T/ws" --on handoff "handoff commitment" >/dev/null

ms() { python3 -c 'import time;print(time.perf_counter_ns())'; }
run() { # label, command producing one iteration
  local label=$1; shift
  local t0 t1; t0=$(ms)
  for i in $(seq "$N"); do "$@" "$i" >/dev/null; done
  t1=$(ms)
  python3 -c "print(f'{\"$label\":46s} {($t1-$t0)/$N/1e6:7.2f} ms/op  (n=$N, includes process spawn)')"
}
start() { echo "{\"hook_event_name\":\"SessionStart\",\"session_id\":\"b$1\",\"cwd\":\"$T/ws\",\"source\":\"compact\"}" | "$BIN/rcp-claude" hook; }
turn() { echo "{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"b1\",\"cwd\":\"$T/ws\",\"prompt\":\"hi\"}" | "$BIN/rcp-claude" hook; }
sid=$(start 1 | python3 -c 'import sys,json,re;print(re.search(r"(ses_[0-9a-f]+)",json.load(sys.stdin)["hookSpecificOutput"]["additionalContext"]).group(1))')
ckpt() { (cd "$T/ws" && "$BIN/rcp-claude" checkpoint --session "$sid" --goal "g$1" --decision d --why w); }
unbound() { echo "{\"hook_event_name\":\"SessionStart\",\"session_id\":\"u$1\",\"cwd\":\"/tmp\",\"source\":\"startup\"}" | "$BIN/rcp-claude" hook; }
run "SessionStart(compact) hook, 20 rules, full packet" start
run "UserPromptSubmit hook, unchanged (delta)" turn
run "checkpoint via bridge command (fsync'd)" ckpt
run "SessionStart in an unbound folder" unbound
echo "packet size: $(start 999999 | wc -c) bytes"
