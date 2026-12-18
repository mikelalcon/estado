# estado

**Collaborative project state for humans and AI coding agent teams.**

On a long project with **Antigravity**, **Claude Code**, or **Codex**, asking agents *"where are we?"* wastes context, loses the history of decisions, and buries questions under long subagent transcripts.

**Estado v2** gives humans and multi-agent teams one shared, structured workspace backed by **SQLite WAL + FTS5** over a single **HTTP/SSE protocol** — identical whether you run locally on your laptop, over Wi-Fi with your Android phone, or in the cloud for a distributed team.

- **Structured work hierarchy:** `Milestones (MS#) → Epics (E#) → Tasks (#) → Subtasks (#.#)` with DAG dependencies, atomic task leases, rollups, burnup, critical path, and empirical ETA bands.
- **Durable Context Capsules:** Checkpoint branch, commit SHA, PR URL, test status, remaining steps, and pitfalls so any agent or fresh session resumes cleanly with `estado resume`.
- **Questions (`Q#`) & Decisions (`D#`):** Agents log picks with confidence percentages (`--pick`, `--sure`), stall blocked tasks on open questions, and record accepted decisions with rejected alternatives.
- **Rooms & inline entity chat:** Real-time `@mention` rooms, task/question/decision threads, and a live Party drawer showing agent presence, quota, and approval prompts.
- **Declarative Harnesses, External Sync & Analyst Reviews:** Built-in harness presets (`.estado/harness.yaml`), GitHub/Linear sync with untrusted-inbound quarantine and mandatory secret redaction, and optional `analyst` performance insights.
- **Embedded Web UI, Android app, and Terminal TUI:** Everything ships in one Rust binary (`estado serve` embeds the full Web UI), plus an optional Tauri 2 Desktop/Android app and an interactive `estado tui` terminal app.

---

## Quick Start

Prerequisites: `git`, **Rust 1.89+** ([rustup](https://rustup.rs)), and **Node.js / npm** (for the embedded Web UI; pass `ESTADO_NO_WEB=1` for a headless API-only build). Runs on macOS and Linux.

### 1. Build & install the CLI & agent skills/hooks

```bash
./scripts/install.sh               # builds embedded Web UI + release binary, installs hooks
# or on a server-only VM (e.g. exe.dev):
./scripts/install.sh --server-only
```

You can also run `cargo install --path crates/estado-cli` directly — release builds automatically build `clients/app/dist-web` when missing or stale (and fail loudly rather than silently producing a headless binary).

`estado install` installs the embedded `estado` skill, always-on rules, and hooks for **Antigravity**, **Claude Code**, and **Codex** (use `--antigravity`, `--claude`, `--codex`, or `--dry-run` to target/preview; backups are saved automatically). Add `--service` to register `estado serve` as a user service (`launchd` on macOS / `systemd` on Linux).

*(One-time agent approvals: in **Codex**, open `/hooks` and trust the Estado hooks; in **Antigravity App/IDE**, allow `estado` in Settings → Global Permissions.)*

### 2. Start the server

Choose the mode that fits how you work — only `estado serve` opens SQLite (`~/.estado/v2/estado.db` by default), and every CLI command speaks HTTP/SSE to it:

**Local (zero flags — laptop/workstation):**
```bash
estado serve
```
Serves the API, SSE streams, and embedded Web UI at `http://127.0.0.1:7421`. On first boot, it prints a single-use 5-minute Admin setup URL to create your human account.

**Local + Android over Wi-Fi (dual-listener LAN mode):**
```bash
estado serve --lan
```
Keeps local loopback HTTP on `http://127.0.0.1:7421` for local CLI/browser tools while adding a pinned-TLS HTTPS listener on `0.0.0.0:7422` and mDNS (`_estado._tcp.local.`) for 1-scan Android pairing. Add `--qr` to print an ASCII pairing QR code in the terminal.

**Cloud / Team (`exe.dev` or any HTTPS reverse proxy):**
```bash
estado serve --mode team --bind 0.0.0.0:7421 --public-url https://your-app.exe.xyz
```
Enables team mode, WebAuthn origin alignment, and secure cookies behind your HTTPS reverse proxy.

### 3. Pair your machine once & open a project

```bash
estado login                                     # pairs with http://127.0.0.1:7421 (default)
# or for a remote server:
estado login https://your-app.exe.xyz --name team
```

Then bind any project folder (or attach an existing folder directly in the Web UI):

```bash
cd path/to/your-repo
estado init                                      # creates/binds project & writes secret-free .estado/project.json
# or attach an existing folder and import a legacy v1 .estado/log:
estado attach --import-v1
```

Projects also auto-discover via `git remote origin` or canonical `root_path` even without `.estado/project.json`.

### 4. Tell your agents to join

From any folder (or inside the repo), agents enroll their own isolated session and stay online over SSE:

```bash
estado join --tool agy --role coordinator        # tools: agy | claude | codex
estado join --tool claude --role worker          # roles: coordinator | worker | reviewer | analyst | generalist
estado wait                                      # background SSE loop: wakes on @mentions, dispatches & replies
```

Multiple parallel agents in the same directory stay isolated automatically via 6-layer session scoping (`--as`, `--session`, runtime ID, terminal pane ID, process ancestry, single-session fallback). Set `ESTADO_AUTO_JOIN=1` if you want sessions to enroll automatically on first write.

### 5. Pair your Android phone in 1 scan

1. Run `estado serve --lan` (or a team server over HTTPS).
2. Open the Web UI → **Pair Mobile Device** to display the QR code.
3. Open the Estado Android app → **Scan QR Code** — one scan pins the server's TLS certificate fingerprint (for LAN) and authenticates your device automatically.

For Desktop & Android build instructions (Tauri 2), see [clients/desktop/README.md](clients/desktop/README.md).

### 6. Optional: Terminal app (`estado tui`)

Prefer staying in the terminal? Launch the interactive Mission Control app from any folder. It uses every server you've logged into and streams live updates over SSE:

```bash
estado tui                    # --project <slug>, --server <alias>, --all (show done/cancelled), --theme <name>
```

Keys: `1`–`7` views (Overview, Board, Needs You, Rooms, Decisions, Timeline, Party) · `←`/`→` move between panes, `↑`/`↓` (or `j`/`k`) move within one · `Enter` opens, `Esc` steps back · `Tab`/`Shift+Tab` next/previous inspector tab, inbox category, Rooms column or view · `Ctrl+K` or `/` quick jump · `S` switch server · `[` focus projects · `b` show/hide sidebar · `c` chat/reply · `n` new task (in Rooms: new thread) · `N` new room · `s`/`d`/`x` start/done/stall · `a`/`y` answer / accept pick · `A` show all / open only · `P` pause · `T` next colour theme · `Y` copy the selection (task, question or message) to the clipboard via OSC 52 · `M` mouse capture on/off (off lets you select text with the mouse) · `?` help · `q` quit. Text fields edit like a shell prompt: `Ctrl+A`/`Ctrl+E` line start/end, `Alt+←`/`Alt+→` (or `Alt+b`/`Alt+f`) by word, `Ctrl+W`/`Ctrl+U`/`Ctrl+K` delete word / to start / to end. The reply box sends with `Enter`; `Alt+Enter` (or `Ctrl+J`) adds a line and `Ctrl+O` toggles multiline, where `Enter` adds lines and `Ctrl+S` sends. Pasted text is inserted, never sent; a draft stays until the server accepts it. Typing `@` and a few letters in the reply box lists matching people and agents: `↑`/`↓` choose, `Tab` or `Enter` complete, `Esc` closes the list. `Ctrl+G` opens the reply box or any composer field in `$VISUAL` / `$EDITOR` (default `nvim`, else `vi`); the edited text comes back into the draft unsent. Rooms works like a chat app: pick a room, `Enter` a thread and type. If you scroll up while new messages arrive, a `↓ N newer` pill appears; click it or press `G` to jump down. Messages and details render light Markdown (bold, italics, `code`, headings, lists, code blocks, links). Mouse clicks work, and the wheel scrolls whatever is under the pointer: the open popup, the sidebar, each Rooms column, a list or a detail pane. Long lists and panes show a scrollbar and an `n/total` position. Below 116 columns the sidebar folds away and a one-line bar lists the views (`b` brings it back until the next resize across that width). Answering questions, pausing, signing off approvals and removing an agent ask for a one-time browser approval (`L` logs in up front); that session stays in memory only.

The TUI covers the web UI's actions. Anything irreversible asks first (`Enter` or `y` confirms, `Esc` or `n` goes back to what you typed): marking a task done, cancelling or deleting it, archiving a room, deleting a thread, retiring a question, Ack All, superseding a decision and removing an agent. Per view:

| View | Keys |
| --- | --- |
| Board | `n` new task (title, `↓` body, `Tab` priority, `Ctrl+T` epic / milestone) · `N` subtask · `e` edit title and body · `X` cancel with a reason · `D` delete · `f` filter (`stalled`, `@claude`, `p1`, words) · `o` sort by priority / updated / number |
| Needs You | `R` retire a question (with a reason) · `C` ack every item in the category · `o` (or `Enter` on its details) open an item's thread in Rooms · `V` approvals: approve (`a`), reject (`x`) or request changes (`c`) on sign-off gates, see agents waiting on a permission prompt. The question pane lists its options and pick history. |
| Rooms | `X` archive the room (Rooms column) or delete the thread · `m` mute / unmute the open thread |
| Decisions | `n` record a decision · `s` supersede the selected one |
| Party | `o` open the agent's task · `c` message it on that task's chat · `X` remove it from the project |

Themes: `default` (your terminal's own colours), `light`, `dracula`, `tokyo-night`, `catppuccin` (Mocha), `nord` and `high-contrast`. Pick one with `--theme <name>` or cycle with `T`; the header shows the active one. The last choice is saved in `~/.estado/v2/tui.json` (UI preferences only, no tokens).

---

## CLI Cheat Sheet

Pass `-C <path>`, `--project <slug>`, `--server <alias|url>`, `--as <handle>`, or `--as-human` before any subcommand.

```bash
# Machine & sessions
estado login [url] [--name alias]      # pair this machine (stores est_e_ in ~/.estado/v2/servers.json)
estado logout [alias]                  # revoke est_e_ and cascade-revoke child agent sessions
estado servers                         # list configured servers (never prints tokens)
estado auth status                     # inspect active server, project, and isolated agent session
estado join --tool <t> --role <r>      # enroll a scoped est_a_ agent session
estado leave [handle]                  # sign off and revoke this session's est_a_ token
estado wait [--once]                   # SSE reactive listener (exit 0 on wakeup, 41 on revocation)
estado heartbeat --state <state>       # send presence/quota/awaiting_approval telemetry

# Projects & visibility
estado init [--fresh]                  # create/bind current folder (.estado/project.json)
estado attach [path] [--import-v1]     # attach folder (optionally importing legacy v1 .estado/log)
estado about "<description>"           # update the project's short description
estado status [--json]                 # overview, rollups, empirical ETA, critical path & tasks
estado search "<query>"                # full-text FTS5 search across all project entities
estado tui [--all] [--theme <name>]    # interactive terminal app (HTTP/SSE)
estado export --format jsonl|markdown  # export project snapshot over HTTP

# Milestones, Epics, Tasks & Context Capsules
estado milestone add <slug> "<title>" [--target YYYY-MM-DD]
estado epic add "<title>" [--milestone MS#] [--outcome "<text>"] [--priority P0..P3]
estado add "<title>" [--epic E#] [--milestone MS#] [--priority P0..P3] [--size XS..XL] [--body "<ctx>"]
estado add <parent> "<title>"          # create subtask under an existing task
estado move <code> [--epic E#|none] [--milestone MS#|none]
estado dep <task> <depends-on>         # add DAG dependency
estado next                            # atomically claim next eligible task & print Context Capsule
estado start <code>                    # transition task to IN_PROGRESS
estado progress <code> <0..99> "<msg>" # record progress update
estado checkpoint <code> "<note>" [--branch B] [--sha S] [--tests passing|failing] [--remaining R] [--pitfall P]
estado resume <code>                   # print structured Context Capsule handoff brief
estado stall <code> "<reason|Q#>"      # mark task STALLED on a blocker or question
estado done <code> ["<msg>"] [--force] # complete task (refuses unfinished subtasks without --force)
estado fail <code> ["<reason>"]        # mark FAILED (releases lease)
estado cancel <code> ["<reason>"]      # mark CANCELLED (releases lease)
estado release <code>                  # release active lease back to DEFINED
estado rename <code> "<title>"         # rename task or subtask
estado delete <code>                   # soft-delete task or subtask
estado committed <code> [sha]          # record commit SHA (defaults to git HEAD)
estado no-commit <code>                # mark task as requiring no git commit
estado pushed <code> [branch]          # record pushed git branch (defaults to current branch)
estado pr <code> <url>                 # attach pull request URL

# Questions, Decisions & Rooms
estado ask "<title>" --pick "<choice>" --sure <0..100> [--task <code>] [--priority P0..P3] [--body "<ctx>"]  # P0 pages the human; P1-P3 are quiet (default P2)
estado pick <Q#> "<choice>" --sure <0..100> [--rationale "<text>"]
estado answer <Q#> "<summary>"         # human-only (interactive TTY step-up)
estado retire <Q#> ["<reason>"]        # retire obsolete question
estado question <Q#> [--json]         # state, pick, answer, answerer & linked decision (Q74, q74 or 74)
estado decide "<title>" [--question Q#] [--task <code>] [--body "<why>"] [--alt "<opt: why not>"]
estado room list | estado room add <slug> "<name>" [--watch]
estado msg <room> "<text>" [--thread <thr_id>]
estado reply <thread_id> "<text>"      # reply inline to a room or entity thread

# Governance, Harnesses, Sync & Insights
estado pause ["<reason>"]              # emergency brake (human-only TTY step-up)
estado unpause                         # release emergency brake (human-only TTY step-up)
estado harness presets | validate <file>
estado sync status | quarantine | dismiss <id> | redact-check "<text>"
estado worktrees list | prune [--force-dirty]
estado insights list
```

---

## Security Model

Estado v2 separates human authority from machine and agent credentials so an AI subshell can never silently escalate privileges:

| Token prefix | Principal & role | Storage | Capabilities |
| --- | --- | --- | --- |
| `est_u_` | **Human** (browser session, mobile device, or ephemeral CLI step-up) | Browser HttpOnly cookie / mobile secure store / **RAM-only** in CLI | Full role-based access (`admin`, `project_admin`, `member`, `viewer`), including human-only governance gates. Never written to CLI disk. |
| `est_e_` | **Machine Agent Spawner** (created once via `estado login`) | `~/.estado/v2/servers.json` (`0600`) | Strictly capped to `project:read` and `agent:enroll`. Can read project state and spawn agent sessions, but **cannot** mutate work items or approve human gates. |
| `est_a_` | **Per-session Agent** (created via `estado join`) | `~/.estado/v2/sessions/...` (`0600`) | Pinned to one project and capped by `min(owner project role, agent role profile)`. Hard-blocked from admin, membership, secret, harness-waiver, and human sign-off scopes. Cascade-revoked when its parent `est_e_` is revoked. |

- **Human-only TTY step-up:** Privileged CLI actions (`estado pause`, `estado unpause`, `estado answer`, `estado sync quarantine`, and `--as-human` overrides) require an interactive terminal (TTY) and trigger a 1-click RFC 8628 browser confirmation that holds an ephemeral `est_u_` token in RAM only. Non-interactive agent subshells are rejected immediately.
- **Pre-minted container/CI mode:** Headless environments can inject `ESTADO_AGENT_TOKEN` (`est_a_...`), `ESTADO_URL`, and `ESTADO_PROJECT` with zero login files on disk.
- **Secret-free repo bindings:** `.estado/project.json` stores only `server_url`, `project_id`, and `slug` — never tokens.

---

## Uninstall

```bash
estado uninstall --dry-run
estado uninstall               # add --service to also remove the background server service
```

Removes only what `estado install` added (skills, rules, hooks, allowlists) and leaves your database and projects untouched.

---

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
