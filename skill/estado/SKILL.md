---
name: estado
description: Record project progress in the estado log (tasks, subtasks, progress, stalls, open questions, decisions, commits) with the `estado` command. Use it whenever the project has a `.estado/` folder, and start it (`estado init`) whenever the work has 3+ steps, a written plan, or subagents — even if the user never mentions estado. Also use it for "where are we", "status", "what's pending", resuming after a restart, and to start tracking a session that is already underway (backfill with `estado import`).
---

# estado: keep the project's progress log current

The user watches this project's progress in the estado viewer instead of asking "where are we?".
It replays `.estado/log`, appended via `estado`: tasks or questions you don't log are invisible,
and the log also restores your state after a restart or compaction.

## When

- The project has a `.estado/` folder (look in the current folder and its parents): always keep the log current.
- There is no `.estado/`, but the work has 3+ steps, a written plan, or uses subagents:
  run `estado init` in the project folder, then log the plan.
- estado starts in a session that has already done work: backfill first (see "Adopting mid-session").
- Small one-off questions or edits in a project without `.estado/`: don't start it.

At session start you may get an estado summary injected by a hook. If not, run
`estado status` before doing anything else in a project that has `.estado/`.

## Commands

`add`, `ask` and `decide` print the new id. Use that id afterwards; never guess ids.
`[x]` means optional: leave it out or write the value, never the brackets.

```
estado init [--detail]                    start the log in the current folder
estado about "what is being built"        one line, max 100 characters (latest wins)
estado name ["display name"]              show or set the project's display name (max 40 characters)
estado reply M3 "answer"                  answer the user's message M3
estado add "short title" [--priority P0-P3] [--body "…"]  new task -> 9
estado add 9 "short title" [--priority P0-P3] [--body "…"] new subtask -> 9.1
estado priority 9.1 P1                    set or change task priority (P0 urgent..P3 low)
estado start 9.1 [--expect 15m]
estado progress 9.1 40 "what happened" ["why it is slow"] [--expect 30m]
estado stall 9.1 Q3                       waiting on question Q3
estado stall 9.1 "waiting for CI"         waiting on something else
estado resume 9.1 ["msg"]
estado done 9.1 ["result"] [--body "…"]   mark done (+ optional wrap-up context)
estado fail 9.1 "reason" [--body "…"]     mark failed (+ optional root-cause context)
estado cancel 9.1 "reason"                decided not to do it (stays visible)
estado rename 9.1 "new title"
estado delete 9.1 ["reason"]              created by mistake (hidden)
estado ask [9.2] "short question" --priority P1 --pick "what you'd choose" --sure 80
          [--option "A"]... [--body "full context"] -> Q3 (--why aliases --body; max 9 options)
estado pick Q3 ["new pick"] --sure 90     reevaluate confidence % and/or revise pick on Q3
estado answer Q3 "summary of the answer"
estado retire Q3 "why it no longer matters"
estado decide [Q3] [9.1] "short decision" [--body "full reasoning"] [--alt "option: why not"]... -> D2
estado committed 9.1 [sha]                default: HEAD of your current folder
estado no-commit 9.1 ["why"]              this work needs no commit
estado pushed 9.1 [remote/branch]         default: upstream of the current branch
estado pr 9.1 42
estado describe 9.1 "brief"               detail mode: what the task is (latest wins)
estado context 9.1 "what changed, why..." detail mode: context note (all are kept)
estado detail on|off ["reason"]           switch detail mode
estado clean "reason"                     archive the plan and start fresh
estado import FILE "how it was reconstructed"
estado status                             compact summary; --full for everything
estado handoff [9.1]                      Markdown brief for another agent (whole plan or one task)
estado agents                             list active/recent agents, master role, claims, locks, inbox
estado master [@agent|--take] [--note "…"] show, transfer, or take the single project master role
estado offer 9.1 @agent ["note"]          offer/delegate a task to another agent
estado accept 9.1                         accept an offered task (claims and starts it)
estado lock RESOURCE ["reason"]           acquire advisory lock (`estado unlock RESOURCE` releases)
estado msg @agent "text"                  message a peer agent (`estado inbox` delivers pending items)
estado wait [--agent HANDLE]              background only, see "Questions the user recalls"
```

Use literal arguments only (no `$(...)`, pipes, redirects, `&&`) to stay pre-approved. Quote text with
`"..."` (or `'...'` if it has `$`, backticks, or `!`); text starting with `-` goes after `--`.
Global flags before the verb: `-C PATH` targets another folder; `--as HANDLE` (or `ESTADO_AGENT`) sets your identity.

## Lifecycle

```
task / subtask:  DEFINED -> IN_PROGRESS -> DONE
                              |   ^      \-> FAILED -> (start again) -> IN_PROGRESS
                              v   | resume
                            STALLED (on a question or a reason)
                 any state -> CANCELLED          delete = mistake, hidden
question:        OPEN -> ANSWERED | RETIRED
```

When a question is answered, tasks stalled on it show as ready to resume. Resume them.

## Rules

- Right after `estado init`, or when the summary says there is no description: `estado about`,
  one line on what is being built. Run it again when your understanding changes.
- Log the plan as soon as it exists: one `add` per task, subtasks under their parent; set
  `--priority P0..P3` (or `estado priority ID Pn`) so it is clear why work is ordered this way.
  `DEFINED` means proposed/planned/awaiting go-ahead — whenever you produce a plan, review/audit
  findings, or concrete next-step phases, add them with `estado add` and log any go-ahead question
  via `estado ask` *before* replying (never leave proposed work only in chat or an artifact).
- Log every transition when it happens, not in a batch at the end: start, progress at
  meaningful steps (a sentence, not an essay), stall, resume, done, fail, cancel.
  Run `start` before you touch a step and `done` right after it: the viewer shows what
  is in progress now and how long each step took, so a late `start` hides both.
- Every question goes through `estado ask` first. While discussing an open question, use `estado pick Q3 ["new pick"] --sure PCT` to update confidence or revise your pick.
  When answered, `estado answer`; when moot, `estado retire`.
- A question that blocks a task: `estado ask 9.2 "…"`, then `estado stall 9.2 Q3`.
  After the answer: `estado answer Q3 "…"`, then `estado resume 9.2`.
- When a choice changes the plan, `estado decide` with a short title, `--body` explaining
  the problem, reasoning, and tradeoffs for someone unfamiliar with the codebase, and
  `--alt "option: why not"` for each real alternative not taken.
- After committing: `estado committed ID`. Work that produces no commit (research, setup, a decision): `estado no-commit ID "why"`, so it doesn't show as not committed. After pushing or opening a PR: `estado pushed` / `estado pr`.
- Starting over: retire questions that no longer matter, then `estado clean "reason"`.
- **Title + Body:** keep titles and status lines short (under 80 characters) so lists stay
  scannable, and pass `--body` (multi-line, up to 16 KiB) on tasks, questions, decisions,
  and wrap-ups whenever there is non-trivial context. Write bodies for someone unfamiliar
  with the problem so they can understand everything in the viewer without opening the
  agent console. Never put secrets in the log.
- Never edit `.estado/log` by hand; it is append-only and estado validates every line.

## Detail mode

`--body`, `estado describe`, and `estado context` always work. Turn detail mode on when the
user wants full handoff notes on every task (`estado detail on` / `estado init --detail`):

- `estado describe ID "..."` once per task, when you add it: the goal, constraints, and how
  to know it is done. Describing again replaces the brief. Text may span several lines.
- `estado context ID "..."` after each meaningful step: what changed, why, what is left,
  gotchas, how to verify. Notes are kept in order; write what a newcomer needs, not a diary.
- Up to 16 KiB per text. Never put secrets in either.
- When backfilling in detail mode, include `TASK_DESCRIBED` / `TASK_CONTEXT` lines.
- `estado handoff [ID]` prints the brief to give another agent or a subagent (`estado handoff 9.2`
  output works as a subagent's prompt); it works with detail mode off too.

## Questions the user recalls from the viewer
The user can click an open question in the viewer to have you ask it again. Only if your
session-start summary tells you to keep `estado wait` running (Claude Code, Antigravity),
and only in the main session (never in subagents): keep it running in the background
(Claude: Bash `run_in_background`; Antigravity: `run_command` with `WaitMsBeforeAsync: 500`,
without `IsDaemon`). When it ends, do what it printed, then start it again. If it fails,
tell the user once and don't restart it; if it says it's already running, leave it.
What it prints is a question to put to the user again (ask it in plain words, labeled
with its id), or their reply from the viewer: they accepted your pick or chose an option
(confirm it in one line in chat, then `estado answer`), or rejected your pick (ask what
they want instead).
Other agents: don't run `estado wait`; a recalled question arrives with the user's next
message, in the same form. `estado status` marks a recalled question as RECALLED until then.

## Messages from the user

The user can message you from the viewer; it reaches you like a recalled question. Read it
like a message in your chat, whatever it is (a correction, a new focus, a question, an
idea): finish what you are doing right now, then act on it. Answer every message with
`estado reply M3 "…"` in a sentence or two; the user may be away from the terminal. A real
question back goes through `estado ask`. `MESSAGE … WAITING` in `estado status` reaches
you on its own: don't act on it from there.

## Talking to the user

The log-line format belongs to the log file. In chat, write normally:

- Ask questions in plain language with id, pick, and honest confidence %, e.g. "Q3 (P2): compress
  saves? I'd compress them, 80% sure". Log the same `--pick`, `--sure`, `--priority` (P0 blocks
  everything, P1 blocks critical work, P2 important, P3 can wait), and `--option` for distinct choices.
- When asked how things are going, summarize in plain sentences; don't paste raw log lines or `estado status`.

## Subagents

Give each subagent its task id and this block, so its progress and questions land in the
log directly instead of in a long report:

```
You are on estado task 9.2. Log with literal arguments only:
estado start 9.2 · estado progress 9.2 PCT "msg" · estado ask 9.2 "question" --priority P2 --pick "x" --sure 70 · estado done 9.2 "result"
```

## Adopting mid-session

When estado starts mid-session, reconstruct what you can before continuing:

1. Gather tasks, states, commits, decisions, and open questions from chat, plans, and `git log`.
2. Write `.estado/backfill.txt` (one event per line, ids above `estado status`, timestamps where known):

   ```
   2026-12-01T09:00:00+01:00 NEW_TASK 1 "Design the save format"
   TASK_STARTED 1
   2026-12-01T11:30:00+01:00 TASK_COMMITTED 1 a1b2c3d
   TASK_DONE 1 "format v1"
   NEW_TASK 2 "Region index"
   OPEN_QUESTION Q1 2 "zstd or lz4?"
   DECISION D1 1 "one file per region"
   ```

3. Run `estado import .estado/backfill.txt "reconstructed from <where>"`. It checks the
   whole file and lists every bad line by number; fix them and run it again.
   Delete `.estado/backfill.txt` once the import succeeds.

Don't invent detail you don't have; imported lines are marked reconstructed. Format: `references/format.md`.

## If `estado` is missing

Tell the user once: "estado isn't installed: run `cargo install --path <estado-skill clone>` then
`estado install`". Then carry on without logging; don't write the log by hand.
