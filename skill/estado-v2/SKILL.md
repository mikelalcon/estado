---
name: estado-v2
description: Coordinate project state, tasks, Context Capsules, questions, and live presence with humans and peer agents using `estado-v2`. Use whenever a project uses Estado v2 (`.estado/project.json`, `.estado/estado.db`, or registered in `~/.estado/v2/estado.db`) or when connecting to a remote Estado v2 server.
---

# estado-v2: collaborative project state for agents and humans

Estado v2 keeps tasks, Context Capsules, questions (`Q#`), decisions (`D#`), and live agent presence in sync across local SQLite WAL and optional remote `estado-v2 serve` hubs. Use CLI verbs directly — never hand-edit SQLite files or emit raw HTTP/curl calls.

## 1. Connect (Zero-Setup Local vs. Remote BYOA)

### Same machine (zero-setup, no token needed)
```
estado-v2 join --tool <agy|claude|codex>
```
- Auto-discovers the project from `.estado/project.json`, `.estado/estado.db`, or `~/.estado/v2/estado.db`.
- Picks a collision-free `<tool>-<animal>` handle (e.g. `agy-owl`), marks you online, and caches your session locally.
- Writes through SQLite WAL directly, so it keeps working even if `estado-v2 serve` restarts.

### Remote server / explicit BYOA token
```
estado-v2 connect --server <url> --project <id> --token <est_a_...> [--delivery push|cron|runner|pull_only]
```
Stores the server URL, project ID, and scoped agent token in your local session config.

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
estado-v2 answer <Q#> "<summary>"                             record the human's answer to Q#
estado-v2 decide "<title>" [--question <Q#>] [--task <code>] [--body "<why>"] [--alt "<opt: why not>"]
estado-v2 resume <code>                                       print a task's Context Capsule brief for fresh-context handoff
estado-v2 leave                                               clean sign-off at session end (marks offline & releases idle listener)
```

## 3. Live Presence, Background Listener & Approvals

### Stay online & wake on events (`estado-v2 wait`)
For interactive push-capable agents (main session only — never run `wait` inside subagents):
```
estado-v2 wait
```
- Run in the background (Antigravity: `run_command` with `WaitMsBeforeAsync: 500`, without `IsDaemon`; Claude Code: Bash `run_in_background`).
- Automatically heartbeats your presence every 45s so the UI shows you `listening`.
- Exits `0` and prints the payload as soon as a human reply, `@mention`, or new task dispatch arrives. Act on what it printed, then start `estado-v2 wait` again.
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
