# estado log format (for reading the log)

Read this to understand `.estado/log`. Never edit the log by hand: use the `estado` command.
The one exception is the backfill file (last section). No icons anywhere: state names only.

## Line grammar

```
# estado log v1                  first line; any line starting with # is a comment
<timestamp> <EVENT> <arg> <arg> ...
```

- timestamp: RFC 3339, second precision, local offset: `2026-12-10T15:12:03+01:00`.
- One event per line, arguments separated by spaces.
- Argument shapes:
  - task id: `9` or `9.1`
  - question id: `Q3`; decision id: `D2`
  - percent: `40%`
  - bare word: git sha, `remote/branch`, agent name, session id, PR number
  - `"text"`: JSON-style string with `\"` `\\` `\n` `\t` escapes, always on one line
- Optional arguments are told apart by shape (task id vs `Q..` vs `D..` vs quoted text).
- Unknown events are kept as raw timeline entries (forward compatibility).

## Ids

- Tasks are integers; subtasks are `parent.n` (two levels only). Questions `Qn`, decisions `Dn`.
- The `estado` command allocates every id (printed by `add`, `ask`, `decide`): the next number
  after the highest ever used in the whole log.
- Ids are never reused, even after `CLEAN_TASKS`: `Q3` means one thing forever.
- Only a backfill file numbers its own ids (see below).

## Events

For a subtask id the CLI writes the `SUBTASK_` spelling (`SUBTASK_DONE 9.1`); replay treats both
spellings alike. `[x]` marks an optional argument.

| Event | Arguments | Meaning |
|---|---|---|
| `NEW_TASK`, `NEW_SUBTASK` | id "title" | becomes DEFINED |
| `UPDATE_TASK`, `UPDATE_SUBTASK` | id "new title" | rename |
| `TASK_STARTED`, `SUBTASK_STARTED` | id | becomes IN_PROGRESS |
| `TASK_PROGRESS`, `SUBTASK_PROGRESS` | id pct% "msg" ["why slow"] | IN_PROGRESS with percent |
| `TASK_STALLED`, `SUBTASK_STALLED` | id (Qn or "reason") | becomes STALLED |
| `TASK_RESUMED`, `SUBTASK_RESUMED` | id ["msg"] | STALLED back to IN_PROGRESS |
| `TASK_DONE`, `SUBTASK_DONE` | id ["msg"] | becomes DONE |
| `TASK_FAILED`, `SUBTASK_FAILED` | id "reason" | becomes FAILED (can be started again) |
| `TASK_CANCELLED`, `SUBTASK_CANCELLED` | id "reason" | becomes CANCELLED (decided not to do it) |
| `DELETE_TASK`, `DELETE_SUBTASK` | id ["reason"] | created by mistake: hidden from the board, kept in the timeline |
| `TASK_COMMITTED`, `SUBTASK_COMMITTED` | id sha | work is in a local commit (can repeat) |
| `TASK_NO_COMMIT`, `SUBTASK_NO_COMMIT` | id ["reason"] | this work needs no commit (research, setup, a decision) |
| `TASK_PUSHED`, `SUBTASK_PUSHED` | id remote/branch | work is pushed |
| `TASK_PR`, `SUBTASK_PR` | id number-or-url | work has a PR |
| `TASK_DESCRIBED`, `SUBTASK_DESCRIBED` | id "text" | the task's brief; the latest one wins (detail mode) |
| `TASK_CONTEXT`, `SUBTASK_CONTEXT` | id "text" | a context note: what changed, why, what is left; all are kept, in order (detail mode) |
| `TASK_EXPECT`, `SUBTASK_EXPECT` | id dur | expected working duration (e.g. `900s`, `15m`); latest wins |
| `TASK_PRIORITY`, `SUBTASK_PRIORITY` | id P0-P3 | task priority: P0 urgent/critical, P1 high, P2 normal, P3 low (latest wins) |
| `TASK_CLAIM`, `SUBTASK_CLAIM` | id handle | agent claimed ownership of a task or subtask |
| `TASK_RELEASE`, `SUBTASK_RELEASE` | id handle | agent released ownership of a task or subtask |
| `TASK_OFFER`, `SUBTASK_OFFER` | id from to ["note"] | agent offered/delegated a task or subtask to another agent |
| `RESOURCE_LOCK` | resource handle ["reason"] | agent acquired an advisory lock on a named resource or path |
| `RESOURCE_UNLOCK` | resource handle | agent released a resource lock |
| `AGENT_JOIN` | handle tool color mode session ["folder"] | agent joined the project roster (`<tool>-<animal>`, color, `push`\|`pull`); first becomes master |
| `AGENT_LEAVE` | handle ["reason"] | agent left the project roster and released its claims/locks |
| `AGENT_MASTER` | handle ["note"] | transfer or take the single project master (coordinator) role |
| `DETAIL_ON`, `DETAIL_OFF` | ["reason"] | detail mode on or off for the project; survives `CLEAN_TASKS` |
| `PROJECT_ABOUT` | "text" | what the project is, one line of at most 100 characters; the latest one wins; survives `CLEAN_TASKS` |
| `PROJECT_NAME` | "text" | the project's display name, one line of at most 40 characters; the latest one wins; survives `CLEAN_TASKS` |
| `CLEAN_TASKS` | ["reason"] | start a new plan; the current plan is archived |
| `OPEN_QUESTION` | Qn [task] "question" | question becomes OPEN |
| `QUESTION_ANSWERED` | Qn "summary" | question becomes ANSWERED |
| `QUESTION_RETIRED` | Qn "why" | question becomes RETIRED (no longer relevant) |
| `QUESTION_RECALLED` | Qn [accept\|option\|reject\|text "text"] | the user, in the viewer, asked for this open question again, or replied: accepted the pick, chose an option ("N. text"), rejected the pick, or sent free text; the agent confirms in chat before `estado answer` |
| `QUESTION_DELIVERED` | Qn | the recall of Qn was handed to the agent |
| `QUESTION_PICK` | Qn N% "text" | the asking agent's pick for open Qn and how sure it is (latest wins) |
| `QUESTION_OPTION` | Qn "text" | a choice offered with open Qn; they add up in order, at most 9 |
| `QUESTION_WHY` | Qn "text" | why Qn is asked (latest wins) |
| `QUESTION_PRIORITY` | Qn P0-P3 | how urgent the answer is: P0 nothing can move, P1 blocks most or critical work, P2 important but work goes on, P3 can wait (latest wins) |
| `DECISION` | Dn [Qn] [task] "decision and why" | a recorded decision |
| `MESSAGE` | Mn [from:@by] [@to] [id] "text" ["from"] | a message from the user or a peer agent (`from:@by`), optionally addressed to `@to` and/or anchored to a task (`9`, `9.1`), question (`Q3`), or decision (`D2`) thread; kept until delivered, across `CLEAN_TASKS` (early lines had a `focus`/`idea` word after the id) |
| `MESSAGE_DELIVERED` | Mn [@handle] | the message reached the agent (optionally tagged with receiving `@handle`) |
| `MESSAGE_REPLY` | Mn [@handle] "text" | an agent's answer to message Mn (optionally tagged with replying `@handle`); they add up in order |
| `DECISION_ALT` | Dn "alternative: why not" | an alternative decision Dn did not take; they add up in order |
| `DECISION_BODY` | Dn "text" | full background and reasoning for decision Dn (up to 16 KiB; latest wins) |
| `SESSION` | agent session-id ["start folder"] | an agent session worked here (resume: `cd "start folder"`) |
| `BACKFILL_START` | "how it was reconstructed" | following lines were reconstructed by `estado import` |
| `BACKFILL_END` | count | end of the reconstructed block |

`SESSION`, `BACKFILL_START` and `BACKFILL_END` are written by estado itself (hooks, `import`).

## Lifecycles

```
task / subtask
DEFINED -> IN_PROGRESS -> DONE
              |   ^    \-> FAILED -> started again -> IN_PROGRESS
              v   | resumed
           STALLED   (reason: Qn or text)
any state -> CANCELLED         DELETE = mistake, hidden

question:  OPEN -> ANSWERED | RETIRED
```

- The history keeps the record that a task stalled, even after it resumes.
- When `Qn` is answered or retired, every task stalled on `Qn` is shown as ready to resume.
- A parent's percent is its own latest progress percent if given; otherwise the share of its
  subtasks that are DONE.
- Committed / pushed / PR are extra information on a task, not states.

## Plans

`CLEAN_TASKS` splits the log into plans. It archives the current plan's tasks, questions and
decisions (browsable as past plans, read-only). Retire questions that no longer matter before
cleaning, and re-ask the ones that still do. Ids keep counting across plans.

## Backfill file (adopting estado mid-session)

The only file you write by hand, e.g. `.estado/backfill.txt`; then run
`estado import .estado/backfill.txt "<how it was reconstructed>"`.

- Same line format as the log, without the header; you number the ids yourself, starting at or
  above the next free ones (an id already used in the log is rejected).
- The timestamp is optional: a line without one inherits the previous line's (the first such line
  gets the import time, so give the first line a timestamp). Good sources are git commit times.
  Blank lines and `#` comments are skipped.
- Validation (the whole file is checked first; every bad line is reported by number and nothing
  is written): known events only; arguments of the right shape; `TASK_`/`SUBTASK_` spelling
  matches the id; ids new; every referenced task or question exists at that point; timestamps
  not in the future and not decreasing.
- `SESSION`, `BACKFILL_START` and `BACKFILL_END` are reserved: import writes those itself, wrapping
  the lines in `BACKFILL_START` ... `BACKFILL_END n`. The viewer marks them as reconstructed.
- Do not invent detail: log only what the conversation, plan files or `git log` show.

## Example

```
# estado log v1
2026-12-10T15:00:00+01:00 SESSION claude 8d3c41b2-6f0e-4a51-9c3e-2b7d1a0f9e11 "/Users/alice/dev/voxel"
2026-12-10T15:12:03+01:00 NEW_TASK 9 "World saving"
2026-12-10T15:12:10+01:00 NEW_SUBTASK 9.1 "Chunk file format"
2026-12-10T15:12:15+01:00 NEW_SUBTASK 9.2 "Region index"
2026-12-10T15:13:00+01:00 SUBTASK_STARTED 9.1
2026-12-10T15:20:44+01:00 SUBTASK_PROGRESS 9.1 40% "Format drafted" "cargo build slow"
2026-12-10T15:31:02+01:00 OPEN_QUESTION Q3 9.2 "zstd or lz4?"
2026-12-10T15:31:05+01:00 SUBTASK_STALLED 9.2 Q3
2026-12-10T15:40:00+01:00 QUESTION_ANSWERED Q3 "zstd"
2026-12-10T15:40:02+01:00 DECISION D2 Q3 9.2 "zstd: 2x faster load"
2026-12-10T15:40:10+01:00 SUBTASK_RESUMED 9.2
2026-12-10T15:55:00+01:00 SUBTASK_DONE 9.1 "4 MB world saves in 80 ms"
2026-12-10T15:55:05+01:00 SUBTASK_COMMITTED 9.1 a1b2c3d
```
