---
name: estado
description: Record project progress in the estado log (tasks, subtasks, progress, stalls, open questions, decisions, commits) with the `estado` command. Use it whenever the project has a `.estado/` folder, and start it (`estado init`) whenever the work has 3+ steps, a written plan, or subagents — even if the user never mentions estado. Also use it for "where are we", "status", "what's pending", resuming after a restart, and to start tracking a session that is already underway (backfill with `estado import`).
---

# estado: keep the project's progress log current

The user watches this project's progress in the estado viewer instead of asking you
"where are we?". It replays `.estado/log`, a file you append to through the `estado`
command. So the log is how the user sees your work: tasks you don't log are invisible,
and questions you don't log can get buried under long reports.
The log also restores your own state after a restart or a context compaction.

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
estado wait                               background only, see "Questions the user recalls"
```

Use literal arguments only: no `$(...)`, pipes, redirects or `&&` chains. That keeps
every call pre-approved and cheap. Put text in double quotes; if it contains `$`,
a backtick or `!`, use single quotes instead. Question or decision text that starts with
`-` goes after `--` (`estado decide -- "-v stays"`).
`-C PATH` (before the command) targets a project from another folder.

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
- Log every transition when it happens, not in a batch at the end: start, progress at
  meaningful steps (a sentence, not an essay), stall, resume, done, fail, cancel.
  Run `start` before you touch a step and `done` right after it: the viewer shows what
  is in progress now and how long each step took, so a late `start` hides both.
- Every question you ask the user goes through `estado ask` first. When they answer,
  `estado answer`. When their reply makes a question moot, `estado retire`.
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

- Ask questions in plain language, labeled with their id, with your pick and how sure you
  are that it is right, e.g. "Q3: should saves be compressed? I'd compress them, 80% sure".
  The user can then say "let's talk about Q3", or just "go ahead" when you are sure.
  Be honest with the number: low when it hangs on the user's taste or facts you lack.
  Log the same pick and number (`--pick`, `--sure`); add `--option` for distinct choices.
- Give every question a priority: P0 nothing can move until it is answered, P1 it blocks
  most of the work or a critical part, P2 important but work goes on, P3 nothing is blocked
  (the user can step away). Say it in chat too: "Q3 (P2): …".
- When asked how things are going, summarize in a few plain sentences. Don't paste raw
  log lines or `estado status` output as the answer.

## Subagents

Give each subagent its task id and this block, so its progress and questions land in the
log directly instead of in a long report:

```
You are on estado task 9.2. Log with literal arguments only:
estado start 9.2 · estado progress 9.2 PCT "msg" · estado ask 9.2 "question" --priority P2 --pick "x" --sure 70 · estado done 9.2 "result"
```

## Adopting mid-session

When estado starts in a session that already did work (the user asks, or the rule above
applies late), reconstruct what you can before continuing:

1. Gather it from the conversation, plan files and `git log`: tasks and their states,
   commits (sha and time), decisions made, questions still waiting for the user.
2. Write it with your file tool to `.estado/backfill.txt`, one event per line in the log
   format, with ids you number yourself (above any id already in `estado status`)
   and timestamps where you know them
   (git commit times are good; a line without a timestamp inherits the previous one):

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

Don't invent detail you don't have: leave out times you don't know, and skip tasks you
can't place. The viewer marks imported lines as reconstructed. The full line format is
in `references/format.md`.

## If `estado` is missing

If the command isn't found, tell the user once: "estado isn't installed: run
`cargo install --path <estado-skill clone>` then `estado install`". Then carry on
without logging. Don't write the log by hand.
