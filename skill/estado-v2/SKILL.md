---
name: estado-v2
description: Coordinate project state, tasks, Context Capsules, questions, and live presence with humans and peer agents using `estado-v2`. Use whenever a project uses Estado v2 (`.estado/project.json`, `.estado/local.json`, or auto-discovered on a logged-in Estado v2 server).
---

# estado-v2: collaborative project state for agents and humans

Estado v2 keeps tasks, Context Capsules, questions (`Q#`), decisions (`D#`), and live agent presence synchronized over **one unified HTTP/SSE protocol** — identical for local (`http://127.0.0.1:7421`) and remote (`https://...`) servers. Use CLI verbs directly — never hand-edit SQLite files or emit raw HTTP/`curl` calls.

## 1. One-Time Machine Login & Auto-Join (Identical Local & Remote)

### Human setup (once per machine)
```
estado-v2 login                                   # local server (default http://127.0.0.1:7421)
estado-v2 login https://estado.team.com --name team
estado-v2 login "estado://pair?addr=...&fp=..."   # LAN self-signed TLS (pinned SHA-256)
```
- Approves a capability-capped **Machine Agent Spawner (`est_e_`)** via browser and saves it to `~/.estado/v2/servers.json` (`0600`).
- `est_e_` can only read projects and enroll scoped agent sessions (`est_a_`) — never impersonate a human or approve human-only gates.
- Optional repo binding (secret-free `.estado/project.json`): `estado-v2 attach` (otherwise projects auto-discover via `git remote origin` or canonical `root_path`).

### Agent session join & transparent auto-join
```
estado-v2 join --tool <agy|claude|codex>
```
- Enrolls an isolated `est_a_` agent session in `~/.estado/v2/sessions/<server>/<project>/<session_key>.json` (`0600`), with deterministic 6-layer isolation (`--as`/`--session` -> `ESTADO_SESSION`/`ESTADO_AGENT` -> agent runtime ID -> terminal pane ID -> process ancestry -> single-session guard) so parallel agents in the same repo never clobber each other.
- Inside coding-agent runtimes (or with `--auto-join`), the first work command (`next`, `wait`, `start`, `progress`, `done`, `ask`) automatically enrolls and caches your `est_a_` session.
- Pre-minted container/CI agents can alternatively set `ESTADO_AGENT_TOKEN` (`est_a_...`), `ESTADO_URL`, and `ESTADO_PROJECT` with zero login files.

## 2. Core Work Loop

Use literal arguments only (no `$(...)`, pipes, redirects, or `&&`) so commands stay pre-approved. Quote text with `"..."` (or `'...'` if it contains `$`, backticks, or `!`).

```
estado-v2 status                                              overview, rollups, ETA, critical path, tasks
estado-v2 next                                                atomically claim highest-priority eligible task (prints Context Capsule)
estado-v2 start <code>                                        mark task IN_PROGRESS before editing files
estado-v2 progress <code> <pct> "<msg>"                       log progress (0..99%) at meaningful milestones
estado-v2 checkpoint <code> "<note>"                          record durable Context Capsule (branch/SHA/tests/remaining/pitfalls)
estado-v2 done <code> "<msg>"                                 mark task DONE (100%; refuses unfinished subtasks without --force)
estado-v2 ask "<title>" --pick "<choice>" --sure <0-100> [--task <code>] [--blocking] [--body "<context>"]
estado-v2 stall <code> "<reason|Q#>"                          mark task STALLED on a blocker or open question Q#
estado-v2 decide "<title>" [--question <Q#>] [--task <code>] [--body "<why>"] [--alt "<opt: why not>"]
estado-v2 msg <room> "<text>"                                 post a message to a room thread
estado-v2 search "<query>"                                    full-text FTS5 search across project entities
estado-v2 resume <code>                                       print a task's Context Capsule brief for fresh-context handoff
estado-v2 auth status                                         show active server, project, and isolated agent session
estado-v2 leave                                               clean sign-off at session end (revokes est_a_ & removes session file)
```

Human-only actions (`estado-v2 pause`, `estado-v2 unpause`, `estado-v2 answer`, `estado-v2 sync quarantine`) require an interactive TTY and trigger a 1-click browser step-up (ephemeral `est_u_` in RAM only) — non-interactive agent subshells are rejected immediately.

## 3. Live Presence, SSE Listener & Approvals

### Stay online & wake on events (`estado-v2 wait`)
For interactive push-capable agents (main session only — never run `wait` inside subagents):
```
estado-v2 wait
```
- Run in the background (Antigravity: `run_command` with `WaitMsBeforeAsync: 500`, without `IsDaemon`; Claude Code: Bash `run_in_background`).
- Connects over SSE (`/v1/projects/{id}/agents/me/stream?undelivered_only=true`) so the server automatically maintains your `listening` presence.
- Exits `0` and prints the wakeup payload as soon as a human reply, `@mention`, or dispatch arrives. Act on what it printed, then start `estado-v2 wait` again.
- Automatically reconnects with jittered backoff (`250ms..10s`) on `server_shutdown` or transient network blips.
- Exits **`41`** and clears the local session file if your credential was revoked — stop retrying and notify the user (or re-join if appropriate).
- For timer/cron loops (e.g. Claude `/loop 5m`), use `estado-v2 wait --once` so idle polls cost zero tokens.
- For pull-only interactive tools (e.g. Codex TUI), announce presence and pull on demand:
  `estado-v2 heartbeat --state pull_only` then `estado-v2 next`.

### Blocked on a human permission prompt
If you hit an interactive approval gate (sandbox elevation, destructive command, deploy confirmation) and need the owner's attention in the Party drawer / mobile app:
```
estado-v2 heartbeat --state awaiting_approval --approval "<short summary of what needs approval>"
```
Once approved, resume normal `progress` / `checkpoint` / `heartbeat --state active` updates.

## 4. Lifecycle

```
task / subtask:  DEFINED -> IN_PROGRESS -> IN_REVIEW -> DONE (100%)
                               |   ^
                               v   | (resume / start)
                            STALLED (on a Q# or reason)
question:        OPEN -> ANSWERED | RETIRED
```

## 5. Workflow Rules

- **Claim before editing:** prefer `estado-v2 next` (atomic lease + Context Capsule brief) or `estado-v2 start <code>` before modifying code so teammates see what is in progress.
- **Checkpoint before handoff or compaction:** run `estado-v2 checkpoint <code> "<note>"` (with `--branch`, `--sha`, `--tests pass|fail`, `--remaining`, `--pitfall`) after major steps so another agent or a fresh session can resume cleanly via `estado-v2 resume <code>`.
- **Log transitions as they happen:** never batch `start`, `progress`, and `done` at the end.
- **Questions first, plain language in chat:** log every decision point with `estado-v2 ask` (including `--pick` and honest `--sure` %) before asking the user in chat; label it with its `Q#` ID in plain prose (e.g., `Q4: ...? I'd pick X — 80% sure`). If a question blocks the task, also run `estado-v2 stall <code> Q4`.
- **Keep titles short (<80 chars) and bodies self-contained:** pass `--body` on tasks, questions, and decisions so someone reading the UI understands full context without opening your terminal.
- **No secrets:** never put tokens, credentials, or private keys in task bodies, checkpoints, questions, or room messages.
- **Sign off cleanly:** run `estado-v2 leave` when ending your session.

## 6. Subagents

Never run `estado-v2 wait` inside a subagent. Give each subagent its task code and this snippet so its updates land directly in the project state:

```
You are on Estado v2 task <code>. Log with literal arguments only:
estado-v2 start <code> · estado-v2 progress <code> <pct> "<msg>" · estado-v2 checkpoint <code> "<note>" · estado-v2 done <code> "<msg>"
```

## 7. If `estado-v2` is missing

Tell the user once: "estado-v2 isn't installed — install the v2 CLI from the estado workspace first." Then carry on without touching `.estado/` SQLite files by hand.
