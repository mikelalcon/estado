# estado

**A progress log that your AI coding agents keep for you, and a terminal viewer to read it.**

On a long project with Claude Code, Codex or Antigravity you keep asking the agent "where
are we?". That costs tokens, the history of how the work moved is lost, and the questions
the agent asks you get buried under long subagent reports.

estado fixes that. The agent records every plan, task, progress step, question and
decision in a small log file in your project, as it works. You open the viewer whenever you
want to know where things stand, and nothing has to be asked or retyped. After a restart,
the agent reads the same log and picks up where it left off.

## Let's start

The fastest path from zero to **CLI + background server + Desktop app** (plus optional **Android**).
Prerequisites: `git`, **Rust 1.89+** ([rustup](https://rustup.rs)), and **Node.js 18+** (for the desktop/mobile UI).

### 1. Install `estado` + background server

```bash
git clone https://github.com/mikelalcon/estado-skill.git
cd estado-skill
cargo install --path . --locked
estado install              # installs skill, rule & hooks for Claude Code, Codex, Antigravity
estado install --server     # registers launchd (macOS) / systemd (Linux) server service
estado serve start          # starts pinned-TLS HTTPS server now and on login
```

*(One-time agent step: in **Codex** run `/hooks` and trust the estado hooks; in **Antigravity IDE/App** allow `estado` in Settings → Global Permissions.)*

### 2. Launch the Desktop app

```bash
cd clients/desktop
npm install
npm run tauri dev           # opens the live desktop app (or `npm run tauri build` for a native bundle)
```

It connects automatically to your local `estado serve` via `~/.estado/server/local` — no pairing needed. Start a multi-step task in Claude Code, Codex, or Antigravity and watch it appear live. *(Prefer the terminal? Run `estado` or `estado all` anytime.)*

### 3. Optional: Android app

Requires Android SDK + NDK (`ANDROID_HOME`, `NDK_HOME`, `JAVA_HOME`), `adb`, and the 64-bit ARM Rust target (`rustup target add aarch64-linux-android`).

```bash
cd clients/desktop
npm run tauri -- android init --ci
cp android-overrides/AndroidManifest.xml src-tauri/gen/android/app/src/main/
cp android-overrides/MainActivity.kt src-tauri/gen/android/app/src/main/java/dev/estado/desktop/
npm run tauri -- android build --apk --debug --target aarch64
adb install -r src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
```

**Pair your phone:**
1. Click the QR icon next to **local** in the desktop app (or run `estado serve pair phone`).
2. Open the Android app (allow **Local network** if prompted on Android 16/17+), tap **+ Server → Scan QR code**, and scan.
3. It connects directly over your LAN (with automatic mDNS rediscovery if your computer's IP changes) and falls back to Tailscale when you're away from home.

> Need more detail on agent flags, remote TUI mode, or uninstalling? See [Install](#install), [Server](#server), and [clients/desktop/README.md](clients/desktop/README.md).

## What it looks like

The project screen has four windows: open questions, tasks, decisions and the latest
events. Each scrolls on its own; Tab moves between them.

```
estado · voxel · Family LAN voxel game in Rust + Bevy        ▓▓▓▓░░░ 3/7
┌ ❓ Open questions (1) ─────────────────────────────────────────────┐
│ Q5  Keep old saves?                                task 9 · 3m ago │
└────────────────────────────────────────────────────────────────────┘
┏ Tasks ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃ ✅ 8  Terrain caves                             💾 🌐 🔀#41 2d ago ┃
┃ 🔄 9  World saving                                             40% ┃
┃   ✅ 9.1 Chunk file format                               💾 5h ago ┃
┃   ⏳ 9.2 Region index                       ready to resume (Q3 ✓) ┃
┃   ⬜ 9.3 Autosave timer                                            ┃
┃ ⬜ 10 Server split                                                 ┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
┌ Decisions (1) ─────────────────────────────────────────────────────┐
│ D2  zstd: 2x faster load                           task 9 · 6h ago │
└────────────────────────────────────────────────────────────────────┘
┌ Recent ────────────────────────────────────────────────────────────┐
│  3m ago  9  asked Q5: Keep old saves?                              │
│  5h ago  9.1  done: format reads back                              │
└────────────────────────────────────────────────────────────────────┘
▶ resume: claude --resume 8d3c41…
```

Press Enter on a task, or click it, to open its card:

```
┌ 9.2 Region index ──────────────────────── ⏳ STALLED ┐
│ ▓▓▓▓▓▓▓▓░░░░░░░░░░░░ 40%                              │
│ Waiting on Q3 since 11:01 (1h 2m)                     │
│ Time   ██████████▒▒▒▒▒▒   45m working · 1h 2m waiting │
│ Progress                                              │
│  11:00  40%  chunk format read back OK                │
│              🐢 slow: big test world takes 3 minutes  │
│ ❓ Q3 OPEN  Index regions by name or by coordinates?   │
│ History                                               │
│  11:01  stalled, waiting on Q3                        │
│  10:05  started                                       │
└───────────────────────────────────────────────────────┘
```

Each open question shows its priority (P0 nothing can move until it is answered, P1 it
blocks most of the work, P2 important but work goes on, P3 it can wait), the agent's pick
and how sure it is (green from 80%, so you can just say "go ahead"). Click a question and
the agent asks it again in its chat; press `→` for its card, where you can accept the
pick, choose an option or reject it.
`estado all` shows every project you track, with the ones waiting on you first.

## How it works

- **The log.** Each project gets `.estado/log`, one event per line with a timestamp and
  ids (`9`, `9.1`, `Q3`, `D2`). The log is append-only, and every line is checked when it
  is written. It is git-ignored by default.
- **The agent keeps it.** A skill teaches the agent the `estado` commands. An always-on
  instruction and session hooks make it use them: the agent starts a log by itself when the
  work has 3 or more steps, a plan or subagents. The session-start hook gives it a short
  summary of where things stand, and if a turn changed files but logged nothing, the agent
  gets one reminder.
- **You read it.** `estado` opens the viewer, which updates live while the agent works.
  `estado status` prints the same summary as text.
- **Commits too.** Each task can record its local commit (💾), whether it's on GitHub (🌐),
  and its pull request (🔀). That way you can see what still needs to be pushed.

| Agent | Skill + always-on rule | Hooks | Clicked questions arrive |
| --- | --- | --- | --- |
| Claude Code | yes | yes | within about a second, even while the agent is idle |
| Codex | yes | after you trust them (`/hooks`) | with your next message |
| Antigravity | yes | yes (the App/IDE needs one allowlist click) | within about a second, even while the agent is idle |

## Install

You need git and Rust 1.89 or newer (install Rust with [rustup](https://rustup.rs)).
estado runs on macOS and Linux.

```
git clone https://github.com/mikelalcon/estado-skill.git
cd estado-skill
cargo install --path .
estado install --dry-run    # shows every change it would make, as a diff
estado install              # makes them
```

`estado install` sets up all three agents. To set up only one, add `--claude`, `--codex`
or `--antigravity`. It edits files under `~/.claude`, `~/.codex`, `~/.agents` and
`~/.gemini`, and backs up everything it touches to `~/.estado/backups/<time>` first.

Then do the two manual steps:

- **Codex:** hooks only run once you trust them. Open `/hooks` in Codex and trust the estado
  hooks. Do it again after they change.
- **Antigravity:** the installer allows `estado` for the CLI. For the App and IDE, allow the
  command `estado` once in Settings > General > Global Permissions (or Settings > Projects).

To update, pull and run `cargo install --path .` and `estado install` again.

## Quick start

1. **Just work.** Give your agent a task with a few steps. It runs `estado init` and logs
   its plan by itself. You can also run `estado init` yourself in the project folder.
2. **Watch.** In a second terminal, run `estado` in the project folder.
3. **Answer questions.** The agent's questions show as `Q1`, `Q2`… in the chat and on the
   viewer. Say "let's talk about Q3", or click it in the viewer.
4. **Come back later.** After a restart, ask "where are we?". The agent answers from the
   log, and the viewer shows the command to resume the last session.

Already in the middle of a long session? Ask the agent to "start using estado". It rebuilds
what it can from the conversation, the plan files and `git log`, then carries on. The
viewer marks those lines as reconstructed.

## Viewer

`estado` opens the viewer for the current project. `estado all` opens the list of all
registered projects. Each project says whether an agent is there: **agent listening** (it
gets replies and messages within a second), **agent active** (with its next prompt) or
**no agent** (they wait in the log for the next session). Agents give each project a one-line description (`estado about`, at
most 100 characters): it shows under the project's name in `estado all` and after the name
on the project screen. Until a project has one, the session-start summary asks for it.

The Recent window lists the latest events of the current plan, newest first, with how
long ago each happened. It keeps the last 20 by default: `estado --recent 5` keeps 5,
`estado --recent 0` hides it (it also works as `estado --recent 5 all`). The Questions and
Decisions windows appear when there is something in them. Small windows shrink first, so
the task list always keeps room. The timeline (`t`) colors each event by kind: green done, cyan
working, yellow stalled, red failed, magenta questions.

| Key | Action |
| --- | --- |
| `Tab`, `Shift-Tab` | focus the next or previous window (the focused one has the heavy border) |
| `j` / `k`, arrows | select the previous or next line in the focused window (scroll the card and timeline) |
| `PgUp` / `PgDn` | move a window's height (page the card and timeline) |
| mouse wheel | scroll the window under the pointer |
| `Enter`, click | on an open question, the default: when the agent is at least 90% sure of its pick, accept it; otherwise ask the question again in the agent's chat (💬 until delivered). On a task: its card (`j`/`k` scroll, `Esc` or `←` goes back). On a decision: its card, what was decided and the alternatives not taken, and why (Enter there opens its task). On a recent event: the card of its decision or task. A click counts when the button is released on the line it went down on, so a drag sends nothing |
| `→` | details: a question's card (why it is asked, the options, the agent's pick and how sure it is), or the task's card. On a question card, a reply menu: `↑`/`↓` move through the options, accept or reject the pick and ask again, `Enter` sends (shortcuts: `1`-`9`, `y`, `n`, `a`). The agent confirms your reply in chat before it records the answer |
| `Enter` | on the plans and projects screens: open the selected plan or project |
| `m` | write a message to the agent: a correction, a new focus, a question, an idea (`Enter` sends, pasting works). It reads it when it has a chance, like a message in its chat, and its answer shows in Recent |
| `Esc`, `←` | go back |
| `t` | timeline |
| `p` | past plans |
| `a` | all projects |
| `h` | show only pending and failed tasks / show all (not remembered between runs) |
| `f` | forget a missing project (on the all-projects screen) |
| `q`, Ctrl-C | quit |

Icons: ⬜ defined · 🔄 in progress · ⏳ stalled · ✅ done · ❌ failed · 🚫 cancelled ·
❓ open question · 💬 question sent back to the agent · 💾 committed · 🌐 on GitHub ·
🔀 pull request · ❗ done but not committed · 🐢 slow · 📌 decision · ▶ resume.
Finished tasks show how long ago they finished (`2d ago`).

Icons appear only in the viewer. The log, `estado status` and everything the agent reads
use plain state names (`IN_PROGRESS`, `STALLED`, …).

While the viewer runs it captures the mouse, so to select terminal text you have to hold
Option (macOS) or Shift (most Linux terminals). It gives the terminal back when it quits,
panics or gets SIGTERM/SIGHUP. If it's killed with SIGKILL and the terminal prints escape
codes when you move the mouse, run `reset`.

### Asking a question again

Clicking an open question records a recall in the log, and the agent asks it again in its
chat; when the agent is at least 90% sure of its pick, the click accepts the pick instead.
On a question's card (`→`) you can also accept the pick, choose an option or reject the
pick. Either way the agent confirms your reply in chat, then records it with
`estado answer`.

- **Claude Code and Antigravity:** the session-start hook tells the agent to keep
  `estado wait` running in the background. The question arrives within about a second,
  even while the agent is idle. There is one waiter per session, and starting a fresh
  session replaces the old one. If the session is gone, the question is delivered on the
  next prompt or session start.
- **Codex:** there is no background waiter yet. The question arrives with your next
  message, and the viewer says it is queued, not sent.

## Commands

The agent runs these itself. You can too. `add`, `ask` and `decide` print the new id.

```
estado init                               start the log in the current folder
estado about "what is being built"        the project's one-line description (max 100 characters)
estado name ["display name"]              show or set the project's display name (max 40 characters)
estado message [--on ID] "text"           write to the agent (general, or threaded on a task, question, or decision)
estado reply M3 "text"                    the agent's answer to message M3 (shown in the viewer)
estado add "title" [--priority P0-P3]     new task            -> 9
estado add 9 "title" [--priority P0-P3]   new subtask of 9    -> 9.1
estado priority 9.1 P1                    set or change a task's priority (P0 urgent..P3 low)
estado start 9.1
estado progress 9.1 40 "what happened" ["why it is slow"]
estado stall 9.1 Q3                       waiting on question Q3 (or a free-text reason)
estado resume 9.1 ["msg"]
estado done 9.1 ["result"]
estado fail 9.1 "reason"
estado cancel 9.1 "reason"
estado rename 9.1 "new title"
estado delete 9.1 ["reason"]              created by mistake (hidden)
estado ask [9.2] "question" --priority P1 --pick "my choice" --sure 80 [--option "A"]... [--why "context"]
                                          -> Q3 (priority, pick and options are optional)
estado answer Q3 "summary of the answer"
estado retire Q3 "why it no longer matters"
estado decide [Q3] [9.1] "decision, and why" [--alt "option: why not"]...   -> D2
estado committed 9.1 [sha]                default: HEAD
estado pushed 9.1 [remote/branch]         default: upstream of the current branch
estado pr 9.1 42
estado no-commit 9.1 ["why"]              this work needs no commit
estado clean "reason"                     archive the plan and start fresh
estado import FILE "how it was reconstructed"
estado status [--full]                    text summary
estado handoff [9.1]                      Markdown brief for another agent (whole plan or one task)
estado recall Q3 [accept|reject|option N] what the viewer sends: ask Q3 again, or pass your reply to the agent
estado wait                               background only: delivers recalled questions (Claude Code, Antigravity)
estado all                                viewer on all projects
```

To work on a project from another folder, put `-C PATH` before the command. The full log
format is in [skill/estado/references/format.md](skill/estado/references/format.md).

## Server

`estado serve` shares every project on this machine with your own devices, on your
network or over Tailscale: they can read everything the viewer shows, reply to questions
and send messages, and nothing else. Agents never need it: they keep writing their logs
whether it runs or not.

```
estado serve                  # listens on 127.0.0.1 and this machine's private addresses
estado serve pair phone       # QR code and pair URL for a device named "phone"
estado serve clients          # paired devices
estado serve revoke phone     # that device's token stops working at once
estado install --server       # set it up as a service (launchd on macOS, systemd on Linux)
estado serve start            # start the service now and at every login
estado serve stop             # stop it (it starts again at the next login)
```

It listens on port 37823 of 127.0.0.1 and of the machine's LAN (10/8, 172.16/12,
192.168/16) and Tailscale (100.64/10) addresses, never a public one; `--listen ADDR`
(repeatable) chooses instead. It always uses HTTPS with a self-signed certificate made on
first run: the pair code carries its fingerprint, and devices trust only that certificate.
Each paired device gets its own token. A pair code lets a device steer the agents on this
machine, and they run commands, so share it only with your own devices. Clients on this machine need no pairing: they read
the address, fingerprint and a local token from `~/.estado/server/`, which only your user
can read; the server accepts that token only from 127.0.0.1. `estado install --server` writes the service file; `estado serve start` and `stop` drive
launchd or systemd for you. `estado uninstall` stops the service and removes its file.

Limits: a request must arrive whole within 15 s; at most 64 connections are open, at most 8
per address before they show a token, and at most 4 event streams per device (a fifth ends
the oldest). A connection over a limit is closed without an answer: an HTTP answer would
need a TLS handshake first.

The API (`/v1`, a bearer token on every request): `GET /v1/projects`,
`GET /v1/projects/{id}/log?from=N` (raw log lines from line N, with the log's `size` and
`log_id`: a short hash of its first event, so a client that sees a new `log_id` knows the
log was replaced and starts again from 0), `GET /v1/projects/{id}/view` (the
board as JSON), `GET /v1/events` (server-sent events when a project changes, with its size and `log_id`),
`POST /v1/projects/{id}/questions/{q}/reply` (`{"how": "ask|accept|reject|option", "n": 2}`)
and `POST /v1/projects/{id}/messages` (`{"text": "…"}`). Either POST may carry an
`Idempotency-Key` header: a repeat with the same key within 10 minutes gets the first answer
again and writes nothing, so a client can retry safely after a dropped connection.

## Desktop & Android client

A Tauri 2 desktop & Android app lives in [clients/desktop](clients/desktop/README.md) (React +
TypeScript + Tailwind UI over the shared `estado-client` pinned-TLS + SSE + mDNS backend). It
connects automatically to the local `estado serve` via `~/.estado/server/local`, supports pairing
remote servers and phones over LAN or Tailscale (`~/.estado/servers`), renders live project boards,
per-server question inboxes, inline task discussions, voice & text replies, and OS notifications
for new P0/P1 questions.

```bash
cd clients/desktop
npm install
npm run tauri dev       # live desktop window during development
npm run tauri build     # release desktop bundle (.app / .dmg / .AppImage / .deb)
```

For Android setup, wireless ADB install, and pairing instructions, see
[Let's start](#3-optional-android-app) above or [clients/desktop/README.md](clients/desktop/README.md).

## Uninstall

```
estado uninstall --dry-run
estado uninstall
```

This removes only what `estado install` added, and takes the same `--claude`, `--codex`,
`--antigravity` and `--server` flags; with no flag it also stops and removes the server
service if you set one up. Your project logs are not touched. The hooks call the binary by its
absolute path, so run `estado uninstall` before you remove the binary, and run
`estado install` again if the binary moves.

## Development

```
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

CI runs these on Linux for every push; there is a manual macOS run too. Notes on how each
agent loads skills, rules and hooks are in `docs/research.md`, and the skill's tests are in
`skill/estado/evals/`.

## License

Apache License 2.0. See [LICENSE](LICENSE).
