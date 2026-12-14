//! Write verbs: validate against the current plan, then append one event.

use crate::cli::{Cmd, DetailState, RecallHow};
use crate::event::{Event, Stall};
use crate::git;
use crate::ids::{DId, QId, TaskId};
use crate::replay::Board;
use crate::store::{CmdError, Store};
pub use crate::write::{
    MAX_ABOUT, MAX_CHOICE, MAX_NAME, MAX_OPTIONS, MAX_TEXT, Outcome, RecallAction, check,
    checked_append_lines, guard_task_owner, require_actor, resolve_actor, word, write_accept_task,
    write_agent_join, write_agent_leave, write_lock, write_master, write_master_take,
    write_message, write_message_full, write_message_on, write_name, write_offer_task,
    write_offer_task_force, write_pick, write_recall, write_release_task, write_start_task,
    write_task_priority, write_unlock,
};
use std::path::Path;

fn usage<T>(m: impl Into<String>) -> Result<T, CmdError> {
    Err(CmdError::Usage(m.into()))
}

fn ok(stdout: String, warning: Option<String>) -> Outcome {
    Outcome { stdout, warning }
}

fn parse_pct(s: &str) -> Result<u8, CmdError> {
    let n = s.strip_suffix('%').unwrap_or(s);
    match n.parse::<u8>() {
        Ok(p) if p <= 100 && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => Ok(p),
        _ => usage(format!("progress must be 0-100 (40 or 40%), got {s:?}")),
    }
}

fn task_arg(s: &str) -> Result<TaskId, CmdError> {
    s.parse()
        .or_else(|_| usage(format!("not a task id: {s:?}")))
}

fn word_to_q(s: &str) -> Result<QId, CmdError> {
    s.parse()
        .or_else(|_| usage(format!("not a question id: {s:?}")))
}

pub fn run_write(store: &Store, cmd: &Cmd, cwd: &Path) -> Result<Outcome, CmdError> {
    run_write_as(store, cmd, cwd, None)
}

pub fn run_write_as(
    store: &Store,
    cmd: &Cmd,
    cwd: &Path,
    actor: Option<&str>,
) -> Result<Outcome, CmdError> {
    match cmd {
        Cmd::Add {
            first,
            second,
            body,
            priority,
        } => {
            let (parent, title) = match second {
                None => (None, first),
                Some(t) => (Some(task_arg(first)?), t),
            };
            let stamp = crate::clock::stamp(&crate::clock::now());
            store.transact_many(|b| {
                let parent = match parent {
                    None => None,
                    Some(p) if p.is_sub() => {
                        return usage(format!("{p} is a subtask; subtasks cannot have subtasks"));
                    }
                    Some(p) => Some(p.task),
                };
                let id = b.alloc_task(parent);
                let mut evs = vec![Event::NewTask {
                    id,
                    title: title.clone(),
                }];
                if let Some(p) = priority {
                    evs.push(Event::TaskPriority { id, p: *p });
                }
                if let Some(desc) = body.as_ref().filter(|s| !s.trim().is_empty()) {
                    evs.push(Event::Described {
                        id,
                        text: desc.clone(),
                    });
                }
                let lines = checked_lines(b, &stamp, evs)?;
                Ok((lines, ok(id.to_string(), None)))
            })
        }
        Cmd::Priority { id, priority } => write_task_priority(store, *id, *priority),
        Cmd::Start { id, expect, force } => {
            write_start_task(store, *id, expect.as_deref(), actor, *force)
        }
        Cmd::Release { id, force } => write_release_task(store, *id, actor, *force),
        Cmd::Offer {
            id,
            to,
            note,
            force,
        } => write_offer_task_force(store, *id, to, note.as_deref(), actor, *force),
        Cmd::Accept { id, force } => write_accept_task(store, *id, actor, *force),
        Cmd::Lock {
            resource,
            reason,
            force,
        } => write_lock(store, resource, reason.as_deref(), actor, *force),
        Cmd::Unlock { resource, force } => write_unlock(store, resource, actor, *force),
        Cmd::Join {
            tool,
            session,
            mode,
            handle,
        } => {
            let parsed_mode = match mode.as_deref() {
                Some(m) => Some(crate::agents::DeliveryMode::parse(m).ok_or_else(|| {
                    CmdError::Usage(format!("invalid mode {m:?}: expected push or pull"))
                })?),
                None => None,
            };
            let sid = session.clone().unwrap_or_else(|| {
                let ts = crate::clock::now().timestamp().as_second();
                format!("cli-{}-{ts}", std::process::id())
            });
            let folder = cwd.display().to_string();
            let (assigned, color, is_master) = write_agent_join(
                store,
                tool,
                &sid,
                parsed_mode,
                Some(&folder),
                handle.as_deref(),
            )?;
            let role = if is_master { "master" } else { "worker" };
            Ok(ok(format!("{assigned} ({role}, {color})"), None))
        }
        Cmd::Leave { handle, reason } => {
            write_agent_leave(store, handle.as_deref(), actor, reason.as_deref())
        }
        Cmd::Master { target, take, note } => {
            if !*take && target.is_none() {
                let b = store.board()?;
                let out = match b.master.as_deref() {
                    Some(m) => match &b.master_note {
                        Some((_, n)) => format!("MASTER @{m} (note: {n})"),
                        None => format!("MASTER @{m}"),
                    },
                    None => "MASTER none".to_string(),
                };
                return Ok(ok(out, None));
            }
            if *take && target.is_some() {
                return usage("pass either a target handle or --take, not both");
            }
            if *take {
                write_master_take(store, actor, note.as_deref())
            } else {
                write_master(
                    store,
                    target.as_deref().expect("checked"),
                    note.as_deref(),
                    actor,
                    None,
                )
            }
        }
        Cmd::Progress {
            id,
            pct,
            msg,
            slow,
            expect,
            force,
        } => {
            let pct = parse_pct(pct)?;
            let expect_secs = match expect.as_deref() {
                Some(raw) => Some(crate::event::parse_duration_secs(raw).ok_or_else(|| {
                    CmdError::Usage(format!(
                        "invalid duration {raw:?}: use e.g. 30s, 15m, 1h30m (1s to 7d)"
                    ))
                })?),
                None => None,
            };
            store.transact_many_stamped(|b, stamp| {
                let mut evs = vec![Event::Progress {
                    id: *id,
                    pct,
                    msg: msg.clone(),
                    slow: slow.clone(),
                }];
                if let Some(secs) = expect_secs {
                    evs.push(Event::Expect { id: *id, secs });
                }
                evs.extend(guard_task_owner(b, *id, actor, *force, "progress", true)?);
                let (lines, w) = checked_append_lines(b, stamp, evs)?;
                Ok((lines, ok(format!("{id} IN_PROGRESS"), w)))
            })
        }
        Cmd::Stall { id, on, force } => {
            let q = on.parse::<QId>().ok();
            store.transact_many_stamped(|b, stamp| {
                let on = match q {
                    Some(q) => Stall::Question(q),
                    None => Stall::Text(on.clone()),
                };
                let mut evs = vec![Event::Stall { id: *id, on }];
                evs.extend(guard_task_owner(b, *id, actor, *force, "stall", false)?);
                let (lines, w) = checked_append_lines(b, stamp, evs)?;
                Ok((lines, ok(format!("{id} STALLED"), w)))
            })
        }
        Cmd::Resume { id, msg, force } => store.transact_many_stamped(|b, stamp| {
            let mut evs = vec![Event::Resume {
                id: *id,
                msg: msg.clone(),
            }];
            evs.extend(guard_task_owner(b, *id, actor, *force, "resume", true)?);
            let (lines, w) = checked_append_lines(b, stamp, evs)?;
            Ok((lines, ok(format!("{id} IN_PROGRESS"), w)))
        }),
        Cmd::Done {
            id,
            msg,
            body,
            force,
        } => guarded_with_body(
            store,
            *id,
            "DONE",
            "done",
            body.as_deref(),
            actor,
            *force,
            |id| Event::Done {
                id,
                msg: msg.clone(),
            },
        ),
        Cmd::Fail {
            id,
            reason,
            body,
            force,
        } => guarded_with_body(
            store,
            *id,
            "FAILED",
            "fail",
            body.as_deref(),
            actor,
            *force,
            |id| Event::Fail {
                id,
                reason: reason.clone(),
            },
        ),
        Cmd::Cancel { id, reason, force } => store.transact_many_stamped(|b, stamp| {
            let mut evs = vec![Event::Cancel {
                id: *id,
                reason: reason.clone(),
            }];
            evs.extend(guard_task_owner(b, *id, actor, *force, "cancel", false)?);
            let (lines, w) = checked_append_lines(b, stamp, evs)?;
            Ok((lines, ok(format!("{id} CANCELLED"), w)))
        }),
        Cmd::Rename { id, title } => transition(store, *id, "RENAMED", |id| Event::Rename {
            id,
            title: title.clone(),
        }),
        Cmd::Delete { id, reason, force } => store.transact_many_stamped(|b, stamp| {
            let mut evs = vec![Event::Delete {
                id: *id,
                reason: reason.clone(),
            }];
            evs.extend(guard_task_owner(b, *id, actor, *force, "delete", false)?);
            let (lines, w) = checked_append_lines(b, stamp, evs)?;
            Ok((lines, ok(format!("{id} DELETED"), w)))
        }),
        Cmd::Committed { id, sha } => {
            let sha = match sha {
                Some(s) => word("SHA", s)?,
                None => {
                    if !git::is_repo(cwd) {
                        return usage("not in a git repository; pass a SHA");
                    }
                    git::head_short(cwd).map_or_else(|| usage("no commits yet; pass a SHA"), Ok)?
                }
            };
            let label = format!("COMMITTED {sha}");
            transition(store, *id, &label, |id| Event::Committed {
                id,
                sha: sha.clone(),
            })
        }
        Cmd::NoCommit { id, reason } => transition(store, *id, "NO_COMMIT", |id| Event::NoCommit {
            id,
            reason: reason.clone(),
        }),
        Cmd::Pushed { id, target } => {
            let target = match target {
                Some(t) => word("target", t)?,
                None => git::upstream(cwd).map_or_else(
                    || usage("no upstream; pass REMOTE/BRANCH"),
                    |u| word("target", &u),
                )?,
            };
            let label = format!("PUSHED {target}");
            transition(store, *id, &label, |id| Event::Pushed {
                id,
                target: target.clone(),
            })
        }
        Cmd::Pr { id, pr } => {
            let pr = word("PR", pr)?;
            let label = format!("PR {pr}");
            transition(store, *id, &label, |id| Event::Pr { id, pr: pr.clone() })
        }
        Cmd::Describe { id, text } => transition(store, *id, "DESCRIBED", |id| Event::Described {
            id,
            text: text.clone(),
        }),
        Cmd::Context { id, text } => transition(store, *id, "CONTEXT", |id| Event::Context {
            id,
            text: text.clone(),
        }),
        Cmd::Detail { state, reason } => {
            let on = *state == DetailState::On;
            let now = crate::clock::now();
            store.transact_opt_at(&now, |b| {
                // Already in that state: nothing to write.
                Ok((b.detail != on).then(|| {
                    if on {
                        Event::DetailOn {
                            reason: reason.clone(),
                        }
                    } else {
                        Event::DetailOff {
                            reason: reason.clone(),
                        }
                    }
                }))
            })?;
            Ok(ok(
                format!("DETAIL {}", if on { "ON" } else { "OFF" }),
                None,
            ))
        }
        Cmd::Message { args, to, on, from } => {
            let (pos_to, text) = match args.as_slice() {
                [t] => (None, t.as_str()),
                [a, t] => {
                    if to.is_some() {
                        return usage("pass either positional @agent or --to, not both");
                    }
                    (Some(a.as_str()), t.as_str())
                }
                _ => return usage("usage: estado msg [@agent] \"text\""),
            };
            let recipient = to.as_deref().or(pos_to);
            // Stamp `by` ONLY when no human `--from` client is set AND an explicit `--as` /
            // `ESTADO_AGENT` identity was provided — never guess `by` from the sole active agent
            // (which would turn a human CLI command into a self-message), and always honor `--as`
            // even when messaging the master (`recipient.is_none()`).
            let sender_by = if from.is_some() { None } else { actor };
            write_message_full(store, text, from.as_deref(), *on, recipient, sender_by)
        }
        Cmd::Reply { m, text } => store.transact(|b| {
            let by = resolve_actor(b, actor)?;
            let ev = Event::MessageReply {
                m: *m,
                by,
                text: text.clone(),
            };
            check(b, &ev)?;
            Ok((ev, ok(format!("{m} REPLIED"), None)))
        }),
        Cmd::About { text } => {
            let now = crate::clock::now();
            let text = text.trim();
            store.transact_opt_at(&now, |b| {
                let ev = Event::About {
                    text: text.to_string(),
                };
                check(b, &ev)?;
                // The same text again: nothing to write.
                Ok((b.about.as_deref() != Some(text)).then_some(ev))
            })?;
            Ok(ok("ABOUT SET".to_string(), None))
        }
        Cmd::Name { text: None } => {
            let board = store.board()?;
            let out = match board.name {
                Some(n) => format!("{n} (set)"),
                None => format!("{} (from folder)", crate::project::name(&store.root)),
            };
            Ok(ok(out, None))
        }
        Cmd::Name { text: Some(text) } => write_name(store, text),
        Cmd::Clean { reason } => store.transact(|b| {
            let next = b.current().number + 1;
            Ok((
                Event::Clean {
                    reason: reason.clone(),
                },
                ok(format!("plan {next} STARTED"), None),
            ))
        }),
        Cmd::Ask {
            args,
            pick,
            sure,
            options,
            why,
            priority,
        } => {
            let (task, text) = match args.as_slice() {
                [t] => (None, t),
                [k, t] => (Some(task_arg(k)?), t),
                _ => return usage("usage: estado ask [TASK] \"question\""),
            };
            if options.len() > MAX_OPTIONS {
                return usage(format!("{} options; at most 9 options", options.len()));
            }
            let stamp = crate::clock::stamp(&crate::clock::now());
            store.transact_many(|b| {
                let q = b.alloc_q();
                let mut evs = vec![Event::Ask {
                    q,
                    task,
                    text: text.clone(),
                }];
                if let (Some(p), Some(s)) = (pick, sure) {
                    evs.push(Event::Pick {
                        q,
                        sure: *s,
                        text: p.clone(),
                    });
                }
                for o in options {
                    evs.push(Event::QOption { q, text: o.clone() });
                }
                if let Some(w) = why {
                    evs.push(Event::Why { q, text: w.clone() });
                }
                if let Some(p) = priority {
                    evs.push(Event::Priority { q, p: *p });
                }
                let lines = checked_lines(b, &stamp, evs)?;
                Ok((lines, ok(q.to_string(), None)))
            })
        }
        Cmd::Pick {
            q,
            text,
            pick,
            sure,
        } => write_pick(store, *q, text.as_deref().or(pick.as_deref()), *sure),
        Cmd::Answer { q, summary } => store.transact(|b| {
            let ev = Event::Answer {
                q: *q,
                summary: summary.clone(),
            };
            check(b, &ev)?;
            Ok((ev, ok(format!("{q} ANSWERED"), None)))
        }),
        Cmd::Retire { q, why } => store.transact(|b| {
            let ev = Event::Retire {
                q: *q,
                why: why.clone(),
            };
            check(b, &ev)?;
            Ok((ev, ok(format!("{q} RETIRED"), None)))
        }),
        Cmd::Recall { q, how, n } => {
            let action = how.map(|h| match h {
                RecallHow::Accept => RecallAction::Accept,
                RecallHow::Reject => RecallAction::Reject,
                RecallHow::Option => RecallAction::Option,
            });
            write_recall(store, *q, action, *n)
        }
        Cmd::Decide { args, body, alts } => {
            let (text, lead) = match args.split_last() {
                Some((t, lead)) => (t, lead),
                None => return usage("usage: estado decide [QID] [TASK] \"decision\""),
            };
            let (q, task) = match lead {
                [] => (None, None),
                [x] => match x.parse::<QId>() {
                    Ok(q) => (Some(q), None),
                    Err(_) => (
                        None,
                        Some(
                            task_arg(x)
                                .or_else(|_| usage(format!("not a question or task id: {x:?}")))?,
                        ),
                    ),
                },
                [q, t] => (Some(word_to_q(q)?), Some(task_arg(t)?)),
                _ => return usage("usage: estado decide [QID] [TASK] \"decision\""),
            };
            let stamp = crate::clock::stamp(&crate::clock::now());
            store.transact_many(|b| {
                let d: DId = b.alloc_d();
                let mut evs = vec![Event::Decide {
                    d,
                    q,
                    task,
                    text: text.clone(),
                }];
                if let Some(b_text) = body {
                    evs.push(Event::DecisionBody {
                        d,
                        text: b_text.clone(),
                    });
                }
                evs.extend(
                    alts.iter()
                        .map(|a| Event::DecisionAlt { d, text: a.clone() }),
                );
                let lines = checked_lines(b, &stamp, evs)?;
                Ok((lines, ok(d.to_string(), None)))
            })
        }
        other => usage(format!("estado: {other:?} is not a write verb")),
    }
}

/// Render `evs` as log lines, each checked against the board with the lines before it
/// applied, so one write can add an event and the details that refer to it.
fn checked_lines(b: &Board, stamp: &str, evs: Vec<Event>) -> Result<Vec<String>, CmdError> {
    let mut board = b.clone();
    let mut lines = Vec::new();
    for ev in evs {
        check(&board, &ev)?;
        let line = crate::format::render_entry(stamp, ev.name(), &ev.args());
        board.push(&crate::format::parse_line(&line));
        lines.push(line);
    }
    Ok(lines)
}

/// Shared shape of the task verbs: validate the event, warn on odd
/// transitions, write it and print `<id> <label>`.
fn transition(
    store: &Store,
    id: TaskId,
    label: &str,
    make: impl FnOnce(TaskId) -> Event,
) -> Result<Outcome, CmdError> {
    store.transact(|b: &Board| {
        let ev = make(id);
        let w = check(b, &ev)?;
        Ok((ev, ok(format!("{id} {label}"), w)))
    })
}

#[allow(clippy::too_many_arguments)]
fn guarded_with_body(
    store: &Store,
    id: TaskId,
    label: &str,
    verb: &str,
    body: Option<&str>,
    actor: Option<&str>,
    force: bool,
    make: impl FnOnce(TaskId) -> Event,
) -> Result<Outcome, CmdError> {
    let primary = make(id);
    store.transact_many_stamped(|b, stamp| {
        let mut evs = vec![primary];
        if let Some(body_text) = body.filter(|s| !s.trim().is_empty()) {
            evs.push(Event::Context {
                id,
                text: body_text.to_string(),
            });
        }
        evs.extend(guard_task_owner(b, id, actor, force, verb, false)?);
        let (lines, w) = checked_append_lines(b, stamp, evs)?;
        Ok((lines, ok(format!("{id} {label}"), w)))
    })
}
