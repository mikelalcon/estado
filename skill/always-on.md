## estado (progress log)
If the project has a `.estado/` folder, keep its log current with the `estado` command (see the estado skill): log the plan, every task transition, every question you ask the user, and decisions.
If it has no `.estado/` and the work has 3+ steps, a written plan, or subagents, run `estado init` in the project folder first.
`DEFINED` means planned/proposed/awaiting go-ahead (not started): whenever you produce a plan, review/audit findings, or concrete next-step phases, add them as `DEFINED` tasks (`estado add` with `--priority` and `--body`) and log any go-ahead/scope question via `estado ask` *before* replying — never leave proposed work or questions only in chat or an artifact (`cancel`/`delete` is cheap if rejected).
Keep titles short (<80 chars) for the list, and attach `--body` on tasks, questions, and decisions with self-contained context written for someone unfamiliar with the problem so the viewer tells the full story.
In chat, ask questions in plain language labeled with their estado id, with your pick and how sure you are ("Q3: …? I'd pick X — 80% sure"); the log-line format is for the log file only.
