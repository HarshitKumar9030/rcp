# RCP: Remember Context Protocol

RCP keeps what you deliberately asked AI agents to remember outside any one
conversation, and gives it back at the boundary where it matters: after
compaction, on restart, to a delegated agent before it starts, or at handoff.
Records keep their scope, revision and provenance.

Adapters ship for **Claude Code** (`rcp-claude`) and **Codex CLI** (`rcp-codex`).
Both CLIs expose the same hook contract, so the two share one lifecycle adapter
(`crates/rcp/src/adapter`) and differ only in a small profile: client name, event
prefix and command name.

Example: you tell an agent "Use Pier to save progress and decisions on this
repo." The conversation is compacted and the rule drops out of the summary. With
RCP the rule lives in a local record you confirmed, and Claude Code's
`SessionStart(compact)` hook puts it back before the next model turn. A delegated
subagent gets the rules scoped to it through `SubagentStart`, under its own
identity.

* Local only. No account, no cloud service, no model API key. One foreground
  process per user (`rcpd`), a 0600 Unix socket, SQLite.
* Open wire contract: [SPEC.md](SPEC.md) (JSON-RPC 2.0, version 0.1) and
  [schemas/rcp-0.1.schema.json](schemas/rcp-0.1.schema.json). Storage is not part
  of the contract.
* No MCP. Memory reaches the model through lifecycle hooks. The model writes back
  by running native bridge commands in its shell. Each `<rcp-memory>` block
  explains RCP and names the exact command, so neither you nor the model needs
  to know RCP in advance.
* Pier is an optional, opt-in sink for checkpoints. RCP works with no sink at all.
  This milestone ships only a mock sink.

## Three kinds of record

| | Standing instruction | Commitment | Checkpoint |
|---|---|---|---|
| Example | "Keep track of failed approaches in this workspace." | "At handoff, tell the next agent which tests you didn't run." | goal, decisions + why, tried + why ruled out, verified, unverified, next |
| In force when | the user confirms it, until revised or revoked | its event happens (and `not_before` has passed) | always informational, never authority |
| Who writes | user confirms; agents can only propose | user confirms; agents complete it explicitly | any bound session, under its own id |

Unknown stays unknown: a missing reason is stored as `null` and shown as a gap. It
is never inferred.

## Layout

```
crates/rcp/            runtime library + binaries
  src/store.rs           SQLite implementation of every method (private layout)
  src/server.rs          socket server, roles, peer-uid check
  src/bin/rcpd.rs        the runtime (foreground)
  src/bin/rcp.rs         your CLI (user role: bind, remember, revise, revoke, confirm…)
  src/adapter/           shared lifecycle adapter (hooks + native bridge commands)
  src/bin/rcp-claude/    Claude Code profile
  src/bin/rcp-codex.rs   Codex CLI profile
  tests/behaviors.rs     end-to-end tests against the real binaries
  tests/codex.rs         Codex payloads (captured from codex-cli 0.167.0) + Claude↔Codex sharing
crates/rcp-probe/      independent minimal client written only from SPEC.md
demo/claude/run.sh     live demo against the real `claude` CLI, isolated
demo/codex/run.sh      live demo against the real `codex` CLI (+ a Claude→Codex hand-over), isolated
scripts/bench.sh       latency of the hook paths
```

## Build and test

```bash
cargo build --release --workspace
```

```bash
cargo test --workspace
```

## Try it by hand (isolated, nothing installed)

```bash
export RCP_HOME=$(mktemp -d)/home PATH=$PWD/target/release:$PATH
rcpd &                                   # foreground runtime; Ctrl-C or kill to stop
mkdir -p /tmp/rcp-try && rcp project bind /tmp/rcp-try
rcp remember --path /tmp/rcp-try "Use Pier to save progress and decisions on this repo."
rcp commit   --path /tmp/rcp-try --on handoff "Tell the next agent which tests you didn't run."
rcp-claude settings > /tmp/rcp-settings.json      # prints hook config; installs nothing
cd /tmp/rcp-try && claude --settings /tmp/rcp-settings.json
```

Inside that session, the first `<rcp-memory>` block shows the rule. Run `/compact`
and the block comes back. Start a prompt with `handoff` and the commitment
appears. `rcp list`, `rcp show <id>`, `rcp revise <id> "…"` and `rcp revoke <id>`
manage memories from outside the chat. `rcp-probe recall --cwd /tmp/rcp-try`
reads the same state as a separate client.

## Live Claude Code demo

```bash
cargo build --release --workspace && demo/claude/run.sh
```

The script makes a temporary `RCP_HOME` and git workspace under `/tmp`. It passes
hooks with `--settings` for these runs only, uses `--setting-sources project,local`
so your user settings and their hooks stay out, and uses `--strict-mcp-config` so
no MCP servers load. It does not touch `~/.claude`. It runs about eight model
calls (`RCP_DEMO_MODEL`, default `sonnet`) and prints PASS/FAIL for each check,
along with paths to the evidence log, runtime log and database.

## Live Codex demo

```bash
cargo build --release --workspace && demo/codex/run.sh
```

This passes hooks and a sandbox permission profile with `-c` for each run and
uses `--ignore-user-config`, so your `~/.codex/config.toml`, plugins and hooks stay
out (auth still comes from `CODEX_HOME`). It also passes
`--dangerously-bypass-hook-trust`, which skips Codex's hook-trust review for those
runs and only for the `rcp-codex` hook the script supplies. Nothing is trusted or
installed persistently. Section 3 also runs Claude Code, to show a real
Claude-to-Codex hand-over.

### Codex boundaries (verified on codex-cli 0.167.0)

* **Hooks:** `SessionStart` (`startup`/`resume`/`compact`), `UserPromptSubmit`,
  `SubagentStart`/`SubagentStop` (parent `session_id` + `agent_id`/`agent_type`),
  `PreCompact`/`PostCompact` (`trigger` `auto`/`manual`), `Stop` and `SessionEnd` all fire.
  `additionalContext` reaches both the main thread and subagents. The hook
  `session_id` equals the `codex exec` thread id.
* **Usage limits:** see [Usage limits](#usage-limits).
* **Hook trust:** Codex runs a non-managed hook only after you review and trust
  it (`/hooks`). A changed hook must be trusted again. `rcp-codex settings`
  prints the hooks; it never trusts them for you.
* **Sandbox:** by default Codex blocks Unix sockets, so the model's
  `rcp-codex checkpoint` fails with a message saying nothing was saved.
  Restoring memory still works, because hooks run outside the sandbox. To let
  the model write back, use the permission profile that `rcp-codex settings`
  prints. It is `:workspace` plus that one socket, with Codex's network proxy on
  and no allowed domains. Without the proxy, `network.enabled = true` would also
  open the internet (measured: `curl` returns 200 instead of a DNS failure). With
  the proxy, `curl` gets a 403 and the socket works. `sandbox_mode` or
  `--sandbox` override this profile.

## Usage limits

RCP cannot query or raise a vendor's limits. It reads what each CLI already
exposes and uses it for one purpose: get work checkpointed before a limit stops a
session, and record honestly when one did.

| | Codex CLI 0.167.0 | Claude Code 2.1.x |
|---|---|---|
| Usage figures | every hook gets `transcript_path`; the rollout's `token_count` events carry `rate_limits` (5h / weekly `used_percent`, `resets_at`, `rate_limit_reached_type`). Read from the file tail. | hooks get none. Only the status line gets `rate_limits` (Pro/Max/Ultra or a spend-limit gateway). Opt-in `rcp-claude statusline` caches them under `$RCP_HOME/usage/` and can pass through your own status line via `RCP_STATUSLINE_CMD`. |
| Limit hit | no failure hook. Detected at the next hook from `rate_limit_reached_type`, recorded once per limit window. | `StopFailure` hook (`error: rate_limit`, `billing_error`, `server_error`, ...), recorded when the turn dies. `Notification` `quota_auto_resume_*` are kept as evidence. |

What the adapter does:

* **Warn threshold.** At 85% or more of any window (`RCP_<CLI>_LIMIT_WARN`, `0`
  disables), each prompt carries an `<rcp-usage>` line telling the model to
  checkpoint now. Stop blocks once if any turn is unsaved (never loops:
  `stop_hook_active`).
* **When a limit stops a turn.** A `limit.hit` gap (or `turn_failed` for other
  API errors) is recorded with the error, the usage figures and the number of
  turns since the last checkpoint. The resumed session sees it under Known
  gaps. So does any later session that inherits that session's checkpoint, in
  Claude Code or Codex. RCP never claims the lost work was saved.

## How the Claude adapter maps lifecycle

| Claude Code hook | RCP action |
|---|---|
| `SessionStart` (`startup`/`resume`/`compact`/`clear`) | register the session (stable id per Claude `session_id`), recall for `session.*`, inject the packet as `additionalContext` |
| `UserPromptSubmit` | prompt starting with `handoff` → full recall for `handoff`; otherwise a delta recall that injects only if a rule was revised or revoked |
| `SubagentStart` | link the child under the parent (`agent_id`, `agent_type`), recall for `subagent.start`, inject into the child |
| `SubagentStop` | record the observed stop. A child with no checkpoint is asked once to record one; if it still has none, that becomes a gap for the parent |
| `Stop` | flush the opt-in sink; after N turns without a checkpoint (`RCP_CLAUDE_NUDGE_TURNS`, default 3, 0 = off), ask once to checkpoint |
| `PreCompact`, `PostCompact`, `SessionEnd` | record lifecycle evidence only |
| runtime unreachable | the event is spooled to `$RCP_HOME/spool` and the model is told memory was not restored. On reconnect the spool is replayed as `adapter_unavailable` gaps |

Codex uses the same mapping through `rcp-codex`, recording evidence as
`codex.SessionStart`, `codex.PreCompact` and so on.

The model writes back with `rcp-claude` or `rcp-codex checkpoint|recall|propose|complete --session <its id>`.
These commands connect with the bridge role, so they cannot confirm or revoke
anything. They also refuse a session that belongs to a different project than the
current directory.

A separate session launched on purpose can carry a trusted reference instead of a
pasted recap: `rcp handoff-ref --session <id>` returns a single-use `rcpref_…`;
start the new Claude with `RCP_HANDOFF_REF=rcpref_… claude …`.

## Security boundary (be precise about it)

* Only processes running as your uid can connect (socket 0600, 0700 dir, peer-uid
  check).
* The user role needs `$RCP_HOME/user.token`. The adapter never reads it, so
  hooks and bridge commands can only propose. **Any process with your uid can read
  that file.** That includes an agent's shell tool. To stop an agent from
  self-confirming, deny it in Claude Code permissions, for example
  `Read(~/.rcp/user.token)` and `Bash(rcp *)`.
  The protocol separates authority, but on one machine and one uid it cannot
  enforce that separation against a hostile local process.
* With sync off (the default), no checkpoint is queued and nothing is delivered.

## Speed

Release build, Apple Silicon, measured by `scripts/bench.sh 200` (including process
spawn of the hook binary):

| path | time |
|---|---|
| `SessionStart(compact)` hook with 20 rules (6 KB packet) | ~2.9 ms |
| `UserPromptSubmit` hook, nothing changed | ~2.6 ms |
| `rcp-claude checkpoint` (fsync'd SQLite commit) | ~3.3 ms |
| hook in an unbound folder | ~2.6 ms |

No async runtime and no background work. One thread per connection, prepared
statement cache, WAL with `synchronous=FULL`. Binaries are 0.4–2.7 MB.

## Status of this milestone

See the report at the end of the session or `git log` for what is verified,
what is mocked, and what remains.
