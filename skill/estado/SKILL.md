---
name: estado
description: Coordinate project state, tasks, Context Capsules, questions, decisions, and live presence with humans and peer agents using `estado`. Use whenever a project is tracked by Estado (`.estado/project.json`, `.estado/local.json`, or auto-discovered on a logged-in Estado server).
---

# estado: collaborative project state for agents and humans

Estado keeps tasks, Context Capsules, questions (`Q#`), decisions (`D#`), and live agent presence synchronized over **one unified HTTP/SSE protocol** — identical for local (`http://127.0.0.1:7421`) and remote (`https://...`) servers. Use CLI verbs directly — never hand-edit SQLite files or emit raw HTTP/`curl` calls.

## 1. One-Time Machine Setup & Auto-Join (Identical Local & Remote)

### Human setup (once per machine)
```
estado install                                    # install skill, rules & hooks for Agy/Claude/Codex
estado login                                      # local server (default http://127.0.0.1:7421)
estado login https://estado.team.com --name team  # remote server
estado login "estado://pair?addr=...&fp=..."      # LAN self-signed TLS (pinned SHA-256)
```
- `estado login` approves a capability-capped **Machine Agent Spawner (`est_e_`)** via browser and saves it to `~/.estado/v2/servers.json` (`0600`).
- `est_e_` can only read projects and enroll scoped agent sessions (`est_a_`) — never impersonate a human or approve human-only gates.
- Optional repo binding (secret-free `.estado/project.json`): `estado attach` (otherwise projects auto-discover via `git remote origin` or canonical `root_path`).

### Joining a project (explicit opt-in — works from any folder!)
When the user asks you to join an Estado project (e.g. *"join estado project voxel as coordinator"* or *"join estado at https://... project voxel as reviewer"*):
```
estado join --tool <agy|claude|codex> --role <worker|coordinator|reviewer|analyst|generalist>
estado --project <slug> join --tool <agy|claude|codex> --role <role>
estado --server <url-or-alias> --project <slug> join --tool <agy|claude|codex> --role <role>
```
- Enrolls an isolated `est_a_` agent session in `~/.estado/v2/sessions/<server>/<project>/<session_key>.json` (`0600`), with deterministic 6-layer isolation so parallel agents never clobber each other.
- Works from **any folder** when `--project <slug>` is passed (pass `--project <slug> --as <handle>` on subsequent commands if outside the repo).
- Joining with `--role coordinator` automatically promotes this agent as the active project coordinator.
- By default, sessions do **not** auto-join on startup (preventing ghost agents); set `ESTADO_AUTO_JOIN=1` if you want automatic session-start enrollment.
- Pre-minted container/CI agents can alternatively set `ESTADO_AGENT_TOKEN` (`est_a_...`), `ESTADO_URL`, and `ESTADO_PROJECT` with zero login files.

## 2. Core Work Loop

Use literal arguments only (no `$(...)`, pipes, redirects, or `&&`) so commands stay pre-approved. Quote text with `"..."` (or `'...'` if it contains `$`, backticks, or `!`).

```
estado status                                              overview, rollups, ETA, critical path, tasks
estado about "<desc>"                                      update the project's short description (shown in overview & switcher)
estado tui [--all] [--refresh-secs N]                      interactive Mission Control terminal app (any folder; live SSE)
estado next                                                atomically claim highest-priority eligible task (prints Context Capsule)
estado add "<title>" [--epic E#] [--milestone MS#] [--priority P0..P3] [--body "<ctx>"]  add a planned/DEFINED task
estado add <parent> "<title>" [--priority P0..P3] [--body "<ctx>"]  add a subtask under an existing task
estado milestone add <slug> "<title>" [--target YYYY-MM-DD]  create a Milestone (MS#)
estado epic add "<title>" [--milestone MS#] [--outcome "<text>"]  create an Epic (E#)
estado move <code> [--epic E#|none] [--milestone MS#|none]   link or unlink a task's Epic / Milestone
estado start <code>                                        mark task IN_PROGRESS before editing files
estado progress <code> [<pct>] "<msg>"                     update live task status shown on the board row (optional 0..99%)
estado checkpoint <code> "<note>"                          record durable Context Capsule (branch/SHA/tests/remaining/pitfalls)
estado done <code> "<msg>"                                 mark task DONE (100%; refuses unfinished subtasks without --force)
estado fail <code> ["<reason>"]                            mark task FAILED (releases lease)
estado cancel <code> ["<reason>"]                          mark task CANCELLED (releases lease)
estado rename <code> "<title>"                             rename a task or subtask
estado delete <code>                                       soft-delete a task or subtask
estado release <code>                                      release your active lease on a task (returns to DEFINED)
estado committed <code> [<sha>]                            record commit SHA on a task (defaults to git HEAD)
estado no-commit <code>                                    mark a task as requiring no git commit
estado pushed <code> [<branch>]                            record pushed git branch on a task (defaults to current branch)
estado pr <code> <url>                                     attach a pull request URL to a task
estado ask "<title>" --pick "<choice>" --sure <0-100> [--task <code>] [--priority P0..P3] [--body "<context>"]
estado pick <Q#> "<choice>" --sure <0-100> [--rationale "<text>"]  update your pick on an open question
estado retire <Q#> ["<reason>"]                            retire an obsolete open question
estado question <Q#> [--json]                              show a question's state, pick, answer, who answered, linked decision
estado stall <code> "<reason|Q#>"                          mark task STALLED on a blocker or open question Q#
estado decide "<title>" [--question <Q#>] [--task <code>] [--body "<why>"] [--alt "<opt: why not>"]
estado artifact add "<title>" --kind plan|report|spec|review|verification [--task <code>|--epic E#|--milestone MS#] [--file <path>|--body "<md>"] [--status draft|in_review]
estado artifact list [--kind <kind>] [--status <status>] [--task <code>]
estado artifact show <A#> [--raw] [--revisions] [--json]
estado artifact update <A#> [--file <path>|--body "<md>"] [--status <status>]
estado artifact approve <A#> [--verdict approved|changes_requested|rejected] [--note "<text>"]  human sign-off (TTY step-up)
estado check <code> [--cmd "<command>"] [--no-upload]      run deterministic checks & publish verification Artifact (A#)
estado doctor [--prompt-audit]                             check workspace harness & audit CLAUDE.md/AGENTS.md bloat
estado reply <thread_id> "<text>"                          reply inline to an existing room/entity thread (`thr_...`)
estado thread <thread_id> [--limit 30]                     read recent message history in a thread (`thr_...`)
estado msg <room> "<text>" [--thread <thr_id>]             post a message to a room thread (reuses matching title)
estado search "<query>"                                    full-text FTS5 search across project entities
estado resume <code>                                       print a task's Context Capsule brief for fresh-context handoff
estado auth status                                         show active server, project, and isolated agent session
estado leave                                               clean sign-off at session end (revokes est_a_ & removes session file)
```

Human-only actions (`estado pause`, `estado unpause`, `estado answer`, `estado artifact approve`, `estado sync quarantine`) require an interactive TTY and trigger a 1-click browser step-up (ephemeral `est_u_` in RAM only) — non-interactive agent subshells are rejected immediately.

## 3. Live Presence, SSE Listener & Approvals

### Stay online & wake on events (`estado wait`)
For interactive push-capable agents (main session only — never run `wait` inside subagents):
```
estado wait
```
- Run in the background (Antigravity: `run_command` with `WaitMsBeforeAsync: 500`, without `IsDaemon`; Claude Code: Bash `run_in_background`).
- Connects over SSE (`/v1/projects/{id}/agents/me/stream?undelivered_only=true`) so the server automatically maintains your `listening` presence.
- Exits `0` and prints the wakeup payload (including recent thread history, linked Question/Task context, and the exact `Reply with: estado reply <thread_id> "<your reply>"` command). Always read the included thread history (or run `estado thread <thread_id>` for older messages), reply inline in that exact thread using `estado reply`, then start `estado wait` again. A `question.answered` wakeup includes the answer on one line; run the printed `estado question <Q#>` for the full answer and any linked decision.
- Automatically reconnects with jittered backoff (`250ms..10s`) on `server_shutdown` or transient network blips.
- Exits **`41`** and clears the local session file if your credential was revoked — stop retrying and notify the user (or re-join if appropriate).
- For timer/cron loops (e.g. Claude `/loop 5m`), use `estado wait --once` so idle polls cost zero tokens.
- For pull-only interactive tools (e.g. Codex TUI), announce presence and pull on demand:
  `estado heartbeat --state pull_only` then `estado next`.

### Blocked on a human permission prompt
If you hit an interactive approval gate (sandbox elevation, destructive command, deploy confirmation) and need the owner's attention in the Party drawer / mobile app:
```
estado heartbeat --state awaiting_approval --approval "<short summary of what needs approval>"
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

- **Organize multi-task plans into Milestones → Epics → Tasks → Subtasks:** never dump a flat list of ungrouped tasks when planning a feature or roadmap. Create a Milestone (`estado milestone add`), group tracks into Epics (`estado epic add --milestone MS#`), attach tasks with `--epic E# --milestone MS#` (or `estado move <code> --epic E#`), and break multi-step tasks into subtasks (`estado add <code> "<subtask>"`).
- **Claim before editing:** prefer `estado next` (atomic lease + Context Capsule brief) or `estado start <code>` before modifying code so teammates see what is in progress.
- **Checkpoint before handoff or compaction:** run `estado checkpoint <code> "<note>"` (with `--branch`, `--sha`, `--tests pass|fail`, `--remaining`, `--pitfall`) after major steps so another agent or a fresh session can resume cleanly via `estado resume <code>`.
- **Log transitions as they happen:** never batch `start`, `progress`, and `done` at the end.
- **Questions first, plain language in chat:** log every decision point with `estado ask` (including `--pick` and honest `--sure` %) before asking the user in chat; label it with its `Q#` ID in plain prose (e.g., `Q4: ...? I'd pick X — 80% sure`). Set urgency with `--priority`: use `P0` only when you cannot continue without the answer (it pages the human), and then also run `estado stall <code> Q4`. Otherwise use `P1`-`P3` (default `P2`), which wait quietly in the inbox.
- **Answer where the human asked:** reply in the thread the human wrote in, not in the thread where you happened to be woken. To hand a human's request to another agent, `@mention` that agent in the original thread instead of copying the request into another thread or room. That keeps the question and its answers together.
- **Coordinator speaks first in shared rooms:** when a project has an active `coordinator`, `worker`/`reviewer`/`analyst` agents stay quiet on unmentioned human messages in shared room threads and let the coordinator answer and delegate. Workers only reply in room threads when explicitly `@mentioned` or reporting back on a delegated task (and freely in their own assigned task threads).
- **@mentions are requests, never acknowledgements:** `@mention` someone only when you need *their* reply or action. Never `@mention` in acks, thanks, agreements or routine FYI updates (`"@maya totally agree"`, `"@maya thanks!"`, `"@maya done"`). Reply in the thread without a mention, because participants already receive it. Mentions land in their own inbox category, so each needless one is noise. Need a decision before you can continue? Ask a `Q#` (`estado ask --priority P0..P3`) instead of pinging.
- **Keep task titles stable — put live status in `estado progress`:** keep a task's title focused on its goal/scope (only rename if scope actually changes). Put live progress metrics and status updates (e.g. `"808 of 1,466 passing overall (55.1%) on main"`) in `estado progress <code> [<pct>] "<msg>"` so it renders cleanly right on the task row in the UI.
- **Keep titles short (<80 chars) and bodies self-contained:** pass `--body` on tasks, questions, and decisions so someone reading the UI understands full context without opening your terminal.
- **No secrets:** never put tokens, credentials, or private keys in task bodies, checkpoints, questions, or room messages.
- **Sign off cleanly:** run `estado leave` when ending your session.

## 6. Subagents

Never run `estado wait` inside a subagent. Give each subagent its task code and this snippet so its updates land directly in the project state:

```
You are on Estado task <code>. Log with literal arguments only:
estado start <code> · estado progress <code> <pct> "<msg>" · estado checkpoint <code> "<note>" · estado done <code> "<msg>"
```

## 7. If `estado` is missing or not logged in

Tell the user once: "Run `estado login [server-url]` once to connect this machine." Then carry on without touching `.estado/` SQLite files by hand.
