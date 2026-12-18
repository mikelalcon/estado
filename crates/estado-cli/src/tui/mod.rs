//! Interactive Mission Control Terminal App (`estado tui`, MS4: #136–#140).
//!
//! Strictly HTTP/SSE-only: launches from any folder using `~/.estado/v2/servers.json`,
//! streams live updates over `/v1/events/stream`, renders 7 full Mission Control views
//! with mouse & `Ctrl+K` quick-jump support, and executes interactive mutations with
//! RAM-only human step-up (`est_u_` never written to disk).

pub mod actions;
pub mod charts;
pub mod engine;
pub mod overlays;
pub mod state;
pub mod theme;
pub mod views;

use crate::session::{CliError, CliResult, GlobalOpts};
use actions::TuiAction;
use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use engine::{EngineCmd, EngineEvent, spawn_engine};
use estado_core::domain::{EntityKind, QuestionState, TaskStatus};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use state::{
    ActiveView, BoardInspectorTab, BoardRow, ClickTarget, ComposerKind, FocusZone, InboxTierTab,
    InlineReplyTarget, JumpTarget, OverlayState, TuiApp,
};
use std::io::{self, IsTerminal};
use std::sync::mpsc::Sender;
use std::time::Duration;

const UI_TICK_MS: u64 = 60;

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> CliResult<Self> {
        enable_raw_mode().map_err(|e| CliError::msg(format!("enable raw mode: {e}")))?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
            let _ = disable_raw_mode();
            return Err(CliError::msg(format!("enter alternate screen: {e}")));
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen, Show);
        let _ = disable_raw_mode();
    }
}

/// Launch the interactive Mission Control TUI from any directory.
pub fn run_tui(opts: &GlobalOpts, refresh_secs: u64, show_all: bool) -> CliResult<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(CliError::msg(
            "`estado tui` requires an interactive TTY terminal",
        ));
    }

    let engine = spawn_engine(opts.clone(), refresh_secs)?;
    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).map_err(|e| CliError::msg(e.to_string()))?;
    terminal.clear().map_err(|e| CliError::msg(e.to_string()))?;

    let mut app = TuiApp::new(show_all);

    while !app.should_quit {
        while let Ok(ev) = engine.event_rx.try_recv() {
            apply_engine_event(&mut app, ev, &engine.cmd_tx);
        }

        terminal
            .draw(|frame| {
                app.click_regions.clear();
                views::render(frame, &mut app);
                overlays::render_overlays(frame, &mut app);
            })
            .map_err(|e| CliError::msg(e.to_string()))?;

        if event::poll(Duration::from_millis(UI_TICK_MS))
            .map_err(|e| CliError::msg(e.to_string()))?
        {
            match event::read().map_err(|e| CliError::msg(e.to_string()))? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    handle_key(&mut app, key, &engine.cmd_tx);
                }
                Event::Mouse(mouse) => {
                    handle_mouse(&mut app, mouse, &engine.cmd_tx);
                }
                _ => {}
            }
        }
    }

    let _ = engine.cmd_tx.send(EngineCmd::Stop);
    Ok(())
}

fn apply_engine_event(app: &mut TuiApp, ev: EngineEvent, cmd_tx: &Sender<EngineCmd>) {
    match ev {
        EngineEvent::ServersLoaded {
            servers,
            active_idx,
        } => {
            app.servers = servers;
            app.active_server_idx = active_idx;
        }
        EngineEvent::ProjectsLoaded {
            server_idx,
            projects,
            active_project_id,
        } => {
            app.active_server_idx = server_idx;
            app.projects = projects;
            app.active_project_id = active_project_id.clone();
            app.sidebar_project_idx = active_project_id
                .as_deref()
                .and_then(|pid| app.projects.iter().position(|p| p.project.id.0 == pid))
                .unwrap_or(0);
            app.snapshot = None;
            app.active_capsule = None;
            app.active_capsule_task_id = None;
            app.active_thread_id = None;
            app.active_thread_messages.clear();
            app.active_thread_subs.clear();
            app.active_entity_key = None;
            app.active_entity_thread_id = None;
            app.active_entity_messages.clear();
        }
        EngineEvent::Snapshot(snap) => {
            // Track whether the open Rooms thread got a newer message so we live-reload it.
            let prev_thread_ts = app
                .active_thread_id
                .as_deref()
                .and_then(|tid| {
                    app.snapshot
                        .as_ref()?
                        .threads
                        .iter()
                        .find(|t| t.id.0 == tid)
                })
                .and_then(|t| t.last_message_at_ms);
            app.apply_snapshot(*snap);
            if app.active_view == ActiveView::Rooms
                && let Some(th) = app.selected_thread()
                && app.active_thread_id.as_deref() == Some(th.id.0.as_str())
                && th.last_message_at_ms != prev_thread_ts
            {
                let _ = cmd_tx.send(EngineCmd::LoadThread {
                    thread_id: th.id.0.clone(),
                });
            }
            request_active_lazy_details(app, cmd_tx);
        }
        EngineEvent::SseState(st) => {
            app.sse_status = st;
        }
        EngineEvent::TaskCapsule { task_id, capsule } => {
            app.active_capsule_task_id = Some(task_id);
            app.active_capsule = capsule.map(|b| *b);
        }
        EngineEvent::ThreadLoaded {
            thread_id,
            messages,
            subscriptions,
        } => {
            app.active_thread_id = Some(thread_id.clone());
            app.active_thread_messages = messages;
            app.active_thread_subs = subscriptions;
            // Only the thread actually open in Rooms is "read"; a late load for a thread the
            // user already left (or a post made from another view) must not clear its unread.
            if app.active_view == ActiveView::Rooms
                && app.selected_thread().map(|t| t.id.0.as_str()) == Some(thread_id.as_str())
            {
                mark_thread_read(app, &thread_id, cmd_tx);
            }
        }
        EngineEvent::EntityChatLoaded {
            entity_key,
            thread_id,
            messages,
        } => {
            app.active_entity_key = Some(entity_key);
            app.active_entity_thread_id = Some(thread_id.clone());
            app.active_entity_messages = messages;
            if matches!(app.active_view, ActiveView::Inbox | ActiveView::Decisions)
                || (app.active_view == ActiveView::Board
                    && app.board_inspector_tab == BoardInspectorTab::Chat)
            {
                mark_thread_read(app, &thread_id, cmd_tx);
            }
        }
        EngineEvent::SearchResults { query, hits } => {
            if let OverlayState::QuickJump {
                query: ref cur_q,
                ref mut loading,
                ..
            } = app.overlay
                && cur_q.trim() == query.trim()
            {
                *loading = false;
                app.last_search_hits = hits;
                app.rebuild_quick_jump_results();
            }
        }
        EngineEvent::ActionSucceeded { message } => {
            app.set_status(message);
        }
        EngineEvent::ActionFailed { message } => {
            app.pending_question_ids.clear();
            app.last_error = Some(message);
        }
        EngineEvent::HumanStepUpStarted {
            action_hint,
            user_code,
            verification_uri,
        } => {
            app.overlay = OverlayState::HumanStepUp {
                action_hint,
                user_code,
                verification_uri,
                error: None,
            };
        }
        EngineEvent::HumanStepUpCompleted { server_idx, handle } => {
            if let Some(srv) = app.servers.get_mut(server_idx) {
                srv.human_handle = Some(handle.clone());
            }
            if matches!(app.overlay, OverlayState::HumanStepUp { .. }) {
                app.overlay = OverlayState::None;
            }
            app.set_status(format!("Human session active in RAM as @{handle}"));
        }
        EngineEvent::HumanStepUpFailed { error } => {
            if let OverlayState::HumanStepUp {
                error: ref mut slot,
                ..
            } = app.overlay
            {
                *slot = Some(error);
            } else {
                app.last_error = Some(error);
            }
        }
        EngineEvent::HumanSessionExpired { server_idx } => {
            if let Some(srv) = app.servers.get_mut(server_idx) {
                srv.human_handle = None;
            }
            app.set_status(HUMAN_SESSION_EXPIRED_NOTICE.to_string());
        }
        EngineEvent::Error(err) => {
            app.last_error = Some(err);
        }
    }
}

/// One-line notice shown instead of a raw, repeating 401 banner when step-up lapses (#169).
const HUMAN_SESSION_EXPIRED_NOTICE: &str =
    "Human session expired; you'll be asked to approve again for actions that need it.";

fn mark_thread_read(app: &mut TuiApp, thread_id: &str, cmd_tx: &Sender<EngineCmd>) {
    if thread_id.is_empty() {
        return;
    }
    let item_ids = app.clear_unread_for_thread_locally(thread_id);
    if !item_ids.is_empty() {
        let _ = cmd_tx.send(EngineCmd::AckInboxItems { item_ids });
    }
}

fn request_active_lazy_details(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    match app.active_view {
        ActiveView::Board => {
            if let Some(t) = app.selected_task() {
                let tid = t.id.0.clone();
                if app.active_capsule_task_id.as_deref() != Some(tid.as_str()) {
                    let _ = cmd_tx.send(EngineCmd::LoadTaskDetails { task_id: tid });
                } else if app.board_inspector_tab == BoardInspectorTab::Chat
                    && let Some(eth) = app.active_entity_thread_id.clone()
                {
                    mark_thread_read(app, &eth, cmd_tx);
                }
            }
        }
        ActiveView::Rooms => {
            if let Some(th) = app.selected_thread() {
                let tid = th.id.0.clone();
                mark_thread_read(app, &tid, cmd_tx);
                if app.active_thread_id.as_deref() != Some(tid.as_str()) {
                    let _ = cmd_tx.send(EngineCmd::LoadThread { thread_id: tid });
                }
            }
        }
        ActiveView::Inbox => {
            if let Some(q) = app.selected_question() {
                let qid = q.id.0.clone();
                let key = format!("question:{qid}");
                if app.active_entity_key.as_deref() != Some(key.as_str()) {
                    let _ = cmd_tx.send(EngineCmd::LoadEntityChat {
                        entity_kind: EntityKind::Question,
                        entity_id: qid,
                    });
                } else if let Some(eth) = app.active_entity_thread_id.clone() {
                    mark_thread_read(app, &eth, cmd_tx);
                }
            }
        }
        ActiveView::Decisions => {
            if let Some(d) = app.selected_decision() {
                let did = d.id.0.clone();
                let key = format!("decision:{did}");
                if app.active_entity_key.as_deref() != Some(key.as_str()) {
                    let _ = cmd_tx.send(EngineCmd::LoadEntityChat {
                        entity_kind: EntityKind::Decision,
                        entity_id: did,
                    });
                } else if let Some(eth) = app.active_entity_thread_id.clone() {
                    mark_thread_read(app, &eth, cmd_tx);
                }
            }
        }
        _ => {}
    }
}

pub fn handle_key(app: &mut TuiApp, key: KeyEvent, cmd_tx: &Sender<EngineCmd>) {
    // Ctrl+C always exits cleanly.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    // Active overlay captures all input first.
    if !matches!(app.overlay, OverlayState::None) {
        handle_overlay_key(app, key, cmd_tx);
        return;
    }

    // Docked inline reply composer captures typing while focused (#149).
    if app.inline_composer.focused {
        handle_inline_composer_key(app, key, cmd_tx);
        return;
    }

    // Global shortcuts
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('k') {
        open_quick_jump(app);
        return;
    }

    // Pane focus & inspector scrolling (#148). Unhandled keys fall through to the actions below.
    if handle_focus_navigation(app, key.code, cmd_tx) {
        return;
    }

    match key.code {
        KeyCode::Char('q') => {
            app.should_quit = true;
        }
        KeyCode::Char('?') => {
            app.overlay = OverlayState::Help;
        }
        KeyCode::Char('/') => {
            open_quick_jump(app);
        }
        KeyCode::Char('b') => {
            app.sidebar_open = !app.sidebar_open;
            if !app.sidebar_open && app.focus == FocusZone::SidebarProjects {
                app.focus = FocusZone::MainList;
            }
        }
        KeyCode::Char('S') => {
            app.overlay = OverlayState::ServerSwitcher {
                selected: app.active_server_idx,
            };
        }
        KeyCode::Char('L') => {
            let _ = cmd_tx.send(EngineCmd::StartHumanStepUp {
                action_hint: "interactive TUI human session".into(),
                pending_action: None,
            });
        }
        KeyCode::Char('r') => {
            let _ = cmd_tx.send(EngineCmd::RefreshNow);
            app.set_status("Refreshing…");
        }
        KeyCode::Char('a') if app.active_view == ActiveView::Inbox => {
            if let Some(q) = app.selected_question()
                && q.state == QuestionState::Open
                && !app.pending_question_ids.contains(&q.id.0)
            {
                let code = format!("Q{}", q.num);
                let hint = q
                    .current_pick
                    .as_deref()
                    .map(|p| format!("Pick ({}%): {p}", q.current_pick_sure.unwrap_or(50)))
                    .unwrap_or_default();
                app.overlay = OverlayState::Composer {
                    kind: ComposerKind::AnswerQuestion {
                        question_id: q.id.0.clone(),
                        code,
                        title: q.title.clone(),
                    },
                    input: String::new(),
                    priority: 1,
                    hint,
                };
            }
        }
        KeyCode::Char('a') => {
            app.show_all = !app.show_all;
            app.clamp_all_selections();
            request_active_lazy_details(app, cmd_tx);
        }
        KeyCode::Char(c @ '1'..='7') => {
            if let Some(v) = ActiveView::from_key_num(c) {
                switch_view(app, v, cmd_tx);
            }
        }
        KeyCode::Char('[') => {
            if app.sidebar_open {
                app.focus = FocusZone::SidebarProjects;
            }
        }
        KeyCode::Char(']') => {
            app.focus = FocusZone::MainList;
        }
        KeyCode::Tab => {
            if app.focus == FocusZone::SidebarProjects {
                app.focus = FocusZone::MainList;
            } else {
                match app.active_view {
                    ActiveView::Board => {
                        app.board_inspector_tab = app.board_inspector_tab.next();
                        app.inspector_scroll = 0;
                        request_active_lazy_details(app, cmd_tx);
                    }
                    ActiveView::Inbox => {
                        app.inbox_tier = app.inbox_tier.next();
                        app.clamp_all_selections();
                        request_active_lazy_details(app, cmd_tx);
                    }
                    ActiveView::Rooms => {
                        let count = app.room_entries().len();
                        if count > 0 {
                            app.room_idx = (app.room_idx + 1) % count;
                            app.thread_state.select(Some(0));
                            app.clamp_all_selections();
                            request_active_lazy_details(app, cmd_tx);
                        }
                    }
                    _ => {
                        let next = app.active_view.next();
                        switch_view(app, next, cmd_tx);
                    }
                }
            }
        }
        KeyCode::BackTab => {
            let prev = app.active_view.prev();
            switch_view(app, prev, cmd_tx);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_selection(app, 1, cmd_tx);
        }
        KeyCode::Up | KeyCode::Char('k') => {
            move_selection(app, -1, cmd_tx);
        }
        KeyCode::Char('g') => {
            move_selection_extreme(app, false, cmd_tx);
        }
        KeyCode::Char('G') => {
            move_selection_extreme(app, true, cmd_tx);
        }
        KeyCode::Enter => {
            if app.focus == FocusZone::SidebarProjects {
                if let Some(p) = app.projects.get(app.sidebar_project_idx) {
                    let pid = p.project.id.0.clone();
                    app.focus = FocusZone::MainList;
                    let _ = cmd_tx.send(EngineCmd::SwitchProject { project_id: pid });
                }
            } else {
                request_active_lazy_details(app, cmd_tx);
            }
        }
        // Interactive actions (#140, #149)
        KeyCode::Char('c') => {
            focus_inline_reply_composer(app);
        }
        KeyCode::Char('n') => {
            app.overlay = OverlayState::Composer {
                kind: ComposerKind::NewTask,
                input: String::new(),
                priority: 2,
                hint: "Priority: P2 (press Tab to cycle P0..P3)".into(),
            };
        }
        KeyCode::Char('s') if app.active_view == ActiveView::Board => {
            if let Some(t) = app.selected_task() {
                let _ = cmd_tx.send(EngineCmd::ExecuteAction(TuiAction::TransitionTask {
                    task_id: t.id.0.clone(),
                    status: TaskStatus::InProgress,
                    reason: None,
                }));
            }
        }
        KeyCode::Char('d') if app.active_view == ActiveView::Board => {
            if let Some(t) = app.selected_task() {
                let _ = cmd_tx.send(EngineCmd::ExecuteAction(TuiAction::CompleteTask {
                    task_id: t.id.0.clone(),
                    msg: None,
                }));
            }
        }
        KeyCode::Char('x') if app.active_view == ActiveView::Board => {
            if let Some(t) = app.selected_task() {
                app.overlay = OverlayState::Composer {
                    kind: ComposerKind::StallTask {
                        task_id: t.id.0.clone(),
                        code: t.code.clone(),
                    },
                    input: String::new(),
                    priority: 1,
                    hint: format!("Stalling task #{}", t.code),
                };
            }
        }
        KeyCode::PageDown => scroll_inspector(app, 5),
        KeyCode::PageUp => scroll_inspector(app, -5),
        KeyCode::Char('y') if app.active_view == ActiveView::Inbox => {
            // Require explicit confirmation modal before accepting a question's recommended pick (#163).
            if let Some(q) = app.selected_question()
                && q.state == QuestionState::Open
                && !app.pending_question_ids.contains(&q.id.0)
                && let Some(pick) = q.current_pick.clone()
            {
                app.overlay = OverlayState::ConfirmAcceptPick {
                    question_id: q.id.0.clone(),
                    code: format!("Q{}", q.num),
                    title: q.title.clone(),
                    pick,
                    sure: q.current_pick_sure,
                };
            } else if app.inbox_tier != InboxTierTab::Blocking
                && let Some(idx) = app.inbox_state.selected()
                && let Some(item) = app.inbox_items_for_active_tier().get(idx)
            {
                let _ = cmd_tx.send(EngineCmd::ExecuteAction(TuiAction::AckInboxItem {
                    item_id: item.id.clone(),
                }));
            }
        }
        KeyCode::Char('P') => {
            let currently_paused = app.snapshot.as_ref().is_some_and(|s| s.project.paused);
            if currently_paused {
                let _ = cmd_tx.send(EngineCmd::ExecuteAction(TuiAction::SetProjectPaused {
                    paused: false,
                    reason: None,
                }));
            } else {
                app.overlay = OverlayState::Composer {
                    kind: ComposerKind::PauseProject,
                    input: String::new(),
                    priority: 0,
                    hint: "Emergency Brake: pauses dispatches, patrols & runners".into(),
                };
            }
        }
        _ => {}
    }
}

/// Views whose right-hand pane (task / question / decision inspector, thread messages) can take
/// keyboard focus.
fn has_inspector(view: ActiveView) -> bool {
    matches!(
        view,
        ActiveView::Board | ActiveView::Inbox | ActiveView::Rooms | ActiveView::Decisions
    )
}

/// Chat panes stick to the newest message: `inspector_scroll` counts lines up from the bottom.
fn inspector_bottom_anchored(app: &TuiApp) -> bool {
    app.active_view == ActiveView::Rooms
        || (app.active_view == ActiveView::Board
            && app.board_inspector_tab == state::BoardInspectorTab::Chat)
}

/// Scroll the focused content pane by `lines` (positive = towards later content / newer
/// messages). Views clamp `inspector_scroll` to the rendered content.
fn scroll_inspector(app: &mut TuiApp, lines: i32) {
    // Top-anchored panes count lines from the top; chat panes count lines up from the bottom.
    let grow = (lines >= 0) != inspector_bottom_anchored(app);
    let n = u16::try_from(lines.unsigned_abs()).unwrap_or(u16::MAX);
    app.inspector_scroll = if grow {
        app.inspector_scroll.saturating_add(n)
    } else {
        app.inspector_scroll.saturating_sub(n)
    };
}

/// Arrow / vim focus model (#148): ←/h list ⇄ sidebar, →/l/Enter list → inspector, ←/h/Esc back;
/// while the inspector is focused j/k/↑/↓ scroll it and g/G jump to its start/end.
/// Returns `true` when the key was consumed.
fn handle_focus_navigation(app: &mut TuiApp, code: KeyCode, cmd_tx: &Sender<EngineCmd>) -> bool {
    match (app.focus, code) {
        (FocusZone::SidebarProjects, KeyCode::Right | KeyCode::Char('l') | KeyCode::Esc) => {
            app.focus = FocusZone::MainList;
        }
        (FocusZone::MainList, KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter)
            if has_inspector(app.active_view) =>
        {
            app.focus = FocusZone::MainSecondary;
            request_active_lazy_details(app, cmd_tx);
        }
        (FocusZone::MainList, KeyCode::Left | KeyCode::Char('h')) if app.sidebar_open => {
            app.focus = FocusZone::SidebarProjects;
        }
        (FocusZone::MainSecondary, KeyCode::Left | KeyCode::Char('h') | KeyCode::Esc) => {
            app.focus = FocusZone::MainList;
        }
        (FocusZone::MainSecondary, KeyCode::Down | KeyCode::Char('j')) => scroll_inspector(app, 1),
        (FocusZone::MainSecondary, KeyCode::Up | KeyCode::Char('k')) => scroll_inspector(app, -1),
        (FocusZone::MainSecondary, KeyCode::Char('g') | KeyCode::Home) => {
            app.inspector_scroll = if inspector_bottom_anchored(app) {
                u16::MAX
            } else {
                0
            };
        }
        (FocusZone::MainSecondary, KeyCode::Char('G') | KeyCode::End) => {
            app.inspector_scroll = if inspector_bottom_anchored(app) {
                0
            } else {
                u16::MAX
            };
        }
        _ => return false,
    }
    true
}

fn open_quick_jump(app: &mut TuiApp) {
    app.last_search_hits.clear();
    app.overlay = OverlayState::QuickJump {
        query: String::new(),
        results: Vec::new(),
        selected: 0,
        loading: false,
    };
    app.rebuild_quick_jump_results();
}

fn focus_inline_reply_composer(app: &mut TuiApp) {
    if app.active_view == ActiveView::Board && app.selected_task().is_some() {
        app.board_inspector_tab = BoardInspectorTab::Chat;
    }
    if let Some(target) = app.active_inline_reply_target() {
        let key = target.key();
        app.focus = FocusZone::MainSecondary;
        app.inline_composer.focus_for(&key);
    }
}

fn submit_inline_composer(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    let Some(target) = app.active_inline_reply_target() else {
        app.inline_composer.focused = false;
        return;
    };
    let key = target.key();
    let Some(body) = app.inline_composer.take_trimmed(&key) else {
        return;
    };
    app.inline_composer.focused = false;
    let action = match target {
        InlineReplyTarget::Thread { thread_id, .. } => {
            TuiAction::PostThreadMessage { thread_id, body }
        }
        InlineReplyTarget::Entity {
            entity_kind,
            entity_id,
            ..
        } => TuiAction::PostEntityMessage {
            entity_kind,
            entity_id,
            body,
        },
    };
    let _ = cmd_tx.send(EngineCmd::ExecuteAction(action));
}

fn handle_inline_composer_key(app: &mut TuiApp, key: KeyEvent, cmd_tx: &Sender<EngineCmd>) {
    let Some(target) = app.active_inline_reply_target() else {
        app.inline_composer.focused = false;
        return;
    };
    let tkey = target.key();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    match key.code {
        KeyCode::Esc => {
            app.inline_composer.focused = false;
        }
        // Scroll the thread messages above while continuing to type.
        KeyCode::PageDown => scroll_inspector(app, 5),
        KeyCode::PageUp => scroll_inspector(app, -5),
        // Toggle single-line <-> multiline mode (#149).
        KeyCode::Char('e') if ctrl => {
            app.inline_composer.multiline = !app.inline_composer.multiline;
        }
        // Send from either single-line or multiline mode.
        KeyCode::Char('s') | KeyCode::Char('d') if ctrl => {
            submit_inline_composer(app, cmd_tx);
        }
        KeyCode::Enter if ctrl => {
            submit_inline_composer(app, cmd_tx);
        }
        // Insert newline & auto-expand into multiline mode.
        KeyCode::Char('j') if ctrl => {
            app.inline_composer.insert_char(&tkey, '\n');
        }
        KeyCode::Enter if alt || shift => {
            app.inline_composer.insert_char(&tkey, '\n');
        }
        KeyCode::Enter => {
            if app.inline_composer.multiline {
                app.inline_composer.insert_char(&tkey, '\n');
            } else {
                submit_inline_composer(app, cmd_tx);
            }
        }
        KeyCode::Char('u') if ctrl => {
            app.inline_composer.clear(&tkey);
        }
        KeyCode::Char('w') if ctrl => {
            app.inline_composer.delete_prev_word(&tkey);
        }
        KeyCode::Backspace => app.inline_composer.backspace(&tkey),
        KeyCode::Delete => app.inline_composer.delete(&tkey),
        KeyCode::Left => app.inline_composer.move_left(&tkey),
        KeyCode::Right => app.inline_composer.move_right(&tkey),
        KeyCode::Home => app.inline_composer.move_home(&tkey),
        KeyCode::End => app.inline_composer.move_end(&tkey),
        KeyCode::Up if app.inline_composer.multiline => {
            app.inline_composer.move_vertical(&tkey, false);
        }
        KeyCode::Down if app.inline_composer.multiline => {
            app.inline_composer.move_vertical(&tkey, true);
        }
        KeyCode::Tab => {
            app.inline_composer.insert_char(&tkey, ' ');
            app.inline_composer.insert_char(&tkey, ' ');
        }
        KeyCode::Char(c) if !ctrl && !alt => {
            app.inline_composer.insert_char(&tkey, c);
        }
        _ => {}
    }
}

fn handle_overlay_key(app: &mut TuiApp, key: KeyEvent, cmd_tx: &Sender<EngineCmd>) {
    match app.overlay.clone() {
        OverlayState::None => {}
        OverlayState::Help => match key.code {
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter => {
                app.overlay = OverlayState::None;
            }
            _ => {}
        },
        OverlayState::HumanStepUp { .. } => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                let _ = cmd_tx.send(EngineCmd::CancelHumanStepUp);
                app.pending_question_ids.clear();
                app.overlay = OverlayState::None;
            }
        }
        OverlayState::ConfirmAcceptPick {
            question_id,
            code,
            pick,
            ..
        } => match key.code {
            // Only an explicit Enter confirms — pressing `y` again NEVER confirms so double-taps
            // or key repeats can never cascade onto the next open question (#163).
            KeyCode::Enter => {
                app.overlay = OverlayState::None;
                if app.pending_question_ids.insert(question_id.clone()) {
                    app.set_status(format!("Answering {code}…"));
                    let _ = cmd_tx.send(EngineCmd::ExecuteAction(TuiAction::AnswerQuestion {
                        question_id,
                        code,
                        summary: pick,
                    }));
                }
            }
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                app.overlay = OverlayState::None;
            }
            _ => {}
        },
        OverlayState::ServerSwitcher { mut selected } => match key.code {
            KeyCode::Esc => app.overlay = OverlayState::None,
            KeyCode::Down | KeyCode::Char('j') => {
                if !app.servers.is_empty() {
                    selected = (selected + 1) % app.servers.len();
                    app.overlay = OverlayState::ServerSwitcher { selected };
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if !app.servers.is_empty() {
                    selected = (selected + app.servers.len() - 1) % app.servers.len();
                    app.overlay = OverlayState::ServerSwitcher { selected };
                }
            }
            KeyCode::Enter => {
                app.overlay = OverlayState::None;
                if selected < app.servers.len() {
                    let _ = cmd_tx.send(EngineCmd::SwitchServer {
                        server_idx: selected,
                        preferred_project: None,
                    });
                }
            }
            _ => {}
        },
        OverlayState::QuickJump {
            mut query,
            results,
            mut selected,
            ..
        } => match key.code {
            KeyCode::Esc => app.overlay = OverlayState::None,
            KeyCode::Down => {
                if !results.is_empty() {
                    selected = (selected + 1) % results.len();
                    if let OverlayState::QuickJump {
                        selected: ref mut s,
                        ..
                    } = app.overlay
                    {
                        *s = selected;
                    }
                }
            }
            KeyCode::Up => {
                if !results.is_empty() {
                    selected = (selected + results.len() - 1) % results.len();
                    if let OverlayState::QuickJump {
                        selected: ref mut s,
                        ..
                    } = app.overlay
                    {
                        *s = selected;
                    }
                }
            }
            KeyCode::Backspace => {
                query.pop();
                let should_search = query.trim().len() >= 2;
                if let OverlayState::QuickJump {
                    query: ref mut q,
                    ref mut loading,
                    ..
                } = app.overlay
                {
                    *q = query.clone();
                    *loading = should_search;
                }
                if should_search {
                    let _ = cmd_tx.send(EngineCmd::Search { query });
                } else {
                    app.last_search_hits.clear();
                }
                app.rebuild_quick_jump_results();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                query.push(c);
                let should_search = query.trim().len() >= 2;
                if let OverlayState::QuickJump {
                    query: ref mut q,
                    ref mut loading,
                    ..
                } = app.overlay
                {
                    *q = query.clone();
                    *loading = should_search;
                }
                if should_search {
                    let _ = cmd_tx.send(EngineCmd::Search { query });
                }
                app.rebuild_quick_jump_results();
            }
            KeyCode::Enter => {
                if let Some(entry) = results.get(selected).cloned() {
                    app.overlay = OverlayState::None;
                    apply_jump_target(app, entry.target, cmd_tx);
                }
            }
            _ => {}
        },
        OverlayState::Composer {
            kind,
            mut input,
            mut priority,
            mut hint,
        } => match key.code {
            KeyCode::Esc => app.overlay = OverlayState::None,
            KeyCode::Tab if matches!(kind, ComposerKind::NewTask) => {
                priority = (priority + 1) % 4;
                hint = format!("Priority: P{priority} (press Tab to cycle P0..P3)");
                app.overlay = OverlayState::Composer {
                    kind,
                    input,
                    priority,
                    hint,
                };
            }
            KeyCode::Backspace => {
                input.pop();
                app.overlay = OverlayState::Composer {
                    kind,
                    input,
                    priority,
                    hint,
                };
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.push(c);
                app.overlay = OverlayState::Composer {
                    kind,
                    input,
                    priority,
                    hint,
                };
            }
            KeyCode::Enter => {
                let trimmed = input.trim().to_string();
                let allow_empty = matches!(kind, ComposerKind::PauseProject);
                if trimmed.is_empty() && !allow_empty {
                    return;
                }
                app.overlay = OverlayState::None;
                let action = match kind {
                    ComposerKind::RoomReply { thread_id, .. } => TuiAction::PostThreadMessage {
                        thread_id,
                        body: trimmed,
                    },
                    ComposerKind::EntityReply {
                        entity_kind,
                        entity_id,
                        ..
                    } => TuiAction::PostEntityMessage {
                        entity_kind,
                        entity_id,
                        body: trimmed,
                    },
                    ComposerKind::AnswerQuestion {
                        question_id, code, ..
                    } => {
                        if !app.pending_question_ids.insert(question_id.clone()) {
                            return;
                        }
                        app.set_status(format!("Answering {code}…"));
                        TuiAction::AnswerQuestion {
                            question_id,
                            code,
                            summary: trimmed,
                        }
                    }
                    ComposerKind::NewTask => TuiAction::CreateTask {
                        title: trimmed,
                        priority,
                    },
                    ComposerKind::StallTask { task_id, .. } => TuiAction::TransitionTask {
                        task_id,
                        status: TaskStatus::Stalled,
                        reason: Some(trimmed),
                    },
                    ComposerKind::PauseProject => TuiAction::SetProjectPaused {
                        paused: true,
                        reason: (!trimmed.is_empty()).then_some(trimmed),
                    },
                };
                let _ = cmd_tx.send(EngineCmd::ExecuteAction(action));
            }
            _ => {}
        },
    }
}

fn apply_jump_target(app: &mut TuiApp, target: JumpTarget, cmd_tx: &Sender<EngineCmd>) {
    match target {
        JumpTarget::Project(pid) => {
            let _ = cmd_tx.send(EngineCmd::SwitchProject { project_id: pid });
        }
        JumpTarget::View(v) => {
            switch_view(app, v, cmd_tx);
        }
        JumpTarget::Task(tid) => {
            app.active_view = ActiveView::Board;
            app.show_all = true;
            let rows = app.board_rows();
            if let Some(snap) = app.snapshot.as_ref()
                && let Some(pos) = rows.iter().position(|r| match r {
                    BoardRow::TaskRow { task_idx, .. } => {
                        snap.tasks.get(*task_idx).is_some_and(|t| t.id.0 == tid)
                    }
                    _ => false,
                })
            {
                app.board_state.select(Some(pos));
            }
            request_active_lazy_details(app, cmd_tx);
        }
        JumpTarget::Question(qid) => {
            app.active_view = ActiveView::Inbox;
            app.inbox_tier = InboxTierTab::Blocking;
            if let Some(pos) = app.open_questions().iter().position(|q| q.id.0 == qid) {
                app.inbox_state.select(Some(pos));
            }
            request_active_lazy_details(app, cmd_tx);
        }
        JumpTarget::Decision(did) => {
            app.active_view = ActiveView::Decisions;
            if let Some(pos) = app.visible_decisions().iter().position(|d| d.id.0 == did) {
                app.decision_state.select(Some(pos));
            }
            request_active_lazy_details(app, cmd_tx);
        }
        JumpTarget::Thread(tid) => {
            app.active_view = ActiveView::Rooms;
            let _ = cmd_tx.send(EngineCmd::LoadThread { thread_id: tid });
        }
    }
}

fn switch_view(app: &mut TuiApp, view: ActiveView, cmd_tx: &Sender<EngineCmd>) {
    app.active_view = view;
    app.focus = FocusZone::MainList;
    app.inline_composer.focused = false;
    app.inspector_scroll = 0;
    app.clamp_all_selections();
    request_active_lazy_details(app, cmd_tx);
}

fn move_selection(app: &mut TuiApp, delta: isize, cmd_tx: &Sender<EngineCmd>) {
    if app.focus == FocusZone::SidebarProjects {
        let len = app.projects.len();
        if len > 0 {
            let cur = app.sidebar_project_idx as isize;
            app.sidebar_project_idx = (cur + delta).clamp(0, (len - 1) as isize) as usize;
        }
        return;
    }

    match app.active_view {
        ActiveView::Board => {
            let rows = app.board_rows();
            if rows.is_empty() {
                return;
            }
            let cur = app.board_state.selected().unwrap_or(0) as isize;
            let mut next = cur + delta;
            while next >= 0 && (next as usize) < rows.len() {
                if matches!(rows[next as usize], BoardRow::TaskRow { .. }) {
                    app.board_state.select(Some(next as usize));
                    app.inspector_scroll = 0;
                    request_active_lazy_details(app, cmd_tx);
                    return;
                }
                next += delta.signum();
            }
        }
        ActiveView::Inbox => {
            let len = match app.inbox_tier {
                InboxTierTab::Blocking => app.open_questions().len(),
                _ => app.inbox_items_for_active_tier().len(),
            };
            step_list(&mut app.inbox_state, len, delta);
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Rooms => {
            let len = app.visible_threads().len();
            step_list(&mut app.thread_state, len, delta);
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Decisions => {
            let len = app.visible_decisions().len();
            step_list(&mut app.decision_state, len, delta);
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Timeline => {
            let len = app.snapshot.as_ref().map(|s| s.events.len()).unwrap_or(0);
            step_list(&mut app.timeline_state, len, delta);
        }
        ActiveView::Party => {
            let len = app.snapshot.as_ref().map(|s| s.agents.len()).unwrap_or(0);
            step_list(&mut app.party_state, len, delta);
        }
        ActiveView::Overview => {
            if delta > 0 {
                app.inspector_scroll = app.inspector_scroll.saturating_add(1);
            } else {
                app.inspector_scroll = app.inspector_scroll.saturating_sub(1);
            }
        }
    }
}

fn move_selection_extreme(app: &mut TuiApp, to_end: bool, cmd_tx: &Sender<EngineCmd>) {
    match app.active_view {
        ActiveView::Board => {
            let rows = app.board_rows();
            let target = if to_end {
                rows.iter()
                    .rposition(|r| matches!(r, BoardRow::TaskRow { .. }))
            } else {
                rows.iter()
                    .position(|r| matches!(r, BoardRow::TaskRow { .. }))
            };
            app.board_state.select(target);
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Inbox => {
            let len = match app.inbox_tier {
                InboxTierTab::Blocking => app.open_questions().len(),
                _ => app.inbox_items_for_active_tier().len(),
            };
            if len > 0 {
                app.inbox_state
                    .select(Some(if to_end { len - 1 } else { 0 }));
            }
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Rooms => {
            let len = app.visible_threads().len();
            if len > 0 {
                app.thread_state
                    .select(Some(if to_end { len - 1 } else { 0 }));
            }
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Decisions => {
            let len = app.visible_decisions().len();
            if len > 0 {
                app.decision_state
                    .select(Some(if to_end { len - 1 } else { 0 }));
            }
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Timeline => {
            let len = app.snapshot.as_ref().map(|s| s.events.len()).unwrap_or(0);
            if len > 0 {
                app.timeline_state
                    .select(Some(if to_end { len - 1 } else { 0 }));
            }
        }
        ActiveView::Party => {
            let len = app.snapshot.as_ref().map(|s| s.agents.len()).unwrap_or(0);
            if len > 0 {
                app.party_state
                    .select(Some(if to_end { len - 1 } else { 0 }));
            }
        }
        ActiveView::Overview => {
            app.inspector_scroll = if to_end { 20 } else { 0 };
        }
    }
}

fn step_list(state: &mut ratatui::widgets::ListState, len: usize, delta: isize) {
    if len == 0 {
        state.select(None);
        return;
    }
    let cur = state.selected().unwrap_or(0) as isize;
    let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
    state.select(Some(next));
}

pub fn handle_mouse(app: &mut TuiApp, mouse: MouseEvent, cmd_tx: &Sender<EngineCmd>) {
    match mouse.kind {
        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
            let down = matches!(mouse.kind, MouseEventKind::ScrollDown);
            let hit = app.hit_test(mouse.column, mouse.row);
            let over_inspector = matches!(
                hit,
                Some(
                    ClickTarget::SelectSecondaryRow(_)
                        | ClickTarget::FocusInlineComposer
                        | ClickTarget::ToggleInlineMultiline
                        | ClickTarget::SelectBoardInspectorTab(_)
                )
            ) || (hit.is_none() && app.focus == FocusZone::MainSecondary);
            if over_inspector {
                scroll_inspector(app, if down { 3 } else { -3 });
            } else if !matches!(hit, Some(ClickTarget::SelectRoom(_))) {
                move_selection(app, if down { 1 } else { -1 }, cmd_tx);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let Some(target) = app.hit_test(mouse.column, mouse.row) else {
                app.inline_composer.focused = false;
                return;
            };
            if !matches!(
                target,
                ClickTarget::FocusInlineComposer | ClickTarget::ToggleInlineMultiline
            ) {
                app.inline_composer.focused = false;
            }
            match target {
                ClickTarget::FocusInlineComposer => {
                    focus_inline_reply_composer(app);
                }
                ClickTarget::ToggleInlineMultiline => {
                    if !app.inline_composer.focused {
                        focus_inline_reply_composer(app);
                    }
                    app.inline_composer.multiline = !app.inline_composer.multiline;
                }
                ClickTarget::SelectServer(idx) => {
                    app.overlay = OverlayState::None;
                    let _ = cmd_tx.send(EngineCmd::SwitchServer {
                        server_idx: idx,
                        preferred_project: None,
                    });
                }
                ClickTarget::SelectProject(idx) => {
                    if let Some(p) = app.projects.get(idx) {
                        app.sidebar_project_idx = idx;
                        let pid = p.project.id.0.clone();
                        let _ = cmd_tx.send(EngineCmd::SwitchProject { project_id: pid });
                    }
                }
                ClickTarget::SelectView(v) => switch_view(app, v, cmd_tx),
                ClickTarget::SelectListRow(idx) => {
                    app.focus = FocusZone::MainList;
                    match app.active_view {
                        ActiveView::Board => app.board_state.select(Some(idx)),
                        ActiveView::Inbox => app.inbox_state.select(Some(idx)),
                        ActiveView::Rooms => app.thread_state.select(Some(idx)),
                        ActiveView::Decisions => app.decision_state.select(Some(idx)),
                        ActiveView::Timeline => app.timeline_state.select(Some(idx)),
                        ActiveView::Party => app.party_state.select(Some(idx)),
                        ActiveView::Overview => {}
                    }
                    app.clamp_all_selections();
                    request_active_lazy_details(app, cmd_tx);
                }
                ClickTarget::SelectSecondaryRow(_) => {
                    app.focus = FocusZone::MainSecondary;
                }
                ClickTarget::SelectBoardInspectorTab(tab) => {
                    app.board_inspector_tab = tab;
                    app.inspector_scroll = 0;
                    request_active_lazy_details(app, cmd_tx);
                }
                ClickTarget::SelectInboxTier(tier) => {
                    app.inbox_tier = tier;
                    app.clamp_all_selections();
                    request_active_lazy_details(app, cmd_tx);
                }
                ClickTarget::SelectRoom(idx) => {
                    app.room_idx = idx;
                    app.thread_state.select(Some(0));
                    app.clamp_all_selections();
                    request_active_lazy_details(app, cmd_tx);
                }
                ClickTarget::SelectThread(idx) => {
                    app.thread_state.select(Some(idx));
                    app.clamp_all_selections();
                    request_active_lazy_details(app, cmd_tx);
                }
                ClickTarget::ToggleSidebar => {
                    app.sidebar_open = !app.sidebar_open;
                }
                ClickTarget::OpenQuickJump => open_quick_jump(app),
                ClickTarget::OpenServerSwitcher => {
                    app.overlay = OverlayState::ServerSwitcher {
                        selected: app.active_server_idx,
                    };
                }
                ClickTarget::OpenHelp => {
                    app.overlay = OverlayState::Help;
                }
                ClickTarget::TriggerHumanLogin => {
                    let _ = cmd_tx.send(EngineCmd::StartHumanStepUp {
                        action_hint: "interactive TUI human session".into(),
                        pending_action: None,
                    });
                }
                ClickTarget::CloseOverlay => {
                    if matches!(app.overlay, OverlayState::HumanStepUp { .. }) {
                        let _ = cmd_tx.send(EngineCmd::CancelHumanStepUp);
                        app.pending_question_ids.clear();
                    }
                    app.overlay = OverlayState::None;
                }
                ClickTarget::QuickJumpRow(idx) => {
                    if let OverlayState::QuickJump { ref results, .. } = app.overlay
                        && let Some(entry) = results.get(idx).cloned()
                    {
                        app.overlay = OverlayState::None;
                        apply_jump_target(app, entry.target, cmd_tx);
                    }
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod mod_tests {
    use super::*;
    use ratatui::layout::Rect;
    use state::TuiServerInfo;
    use std::sync::mpsc;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn keyboard_navigation_quick_jump_composer_and_human_step_up() {
        let (tx, rx) = mpsc::channel();
        let mut app = TuiApp::new(false);
        app.servers.push(TuiServerInfo {
            name: "local".into(),
            server_url: "http://127.0.0.1:7421".into(),
            owner_handle: "maya".into(),
            is_default: true,
            human_handle: None,
        });

        // View switching 1..7 + sidebar toggle
        assert_eq!(app.active_view, ActiveView::Board);
        handle_key(&mut app, press(KeyCode::Char('1')), &tx);
        assert_eq!(app.active_view, ActiveView::Overview);
        handle_key(&mut app, press(KeyCode::Char('7')), &tx);
        assert_eq!(app.active_view, ActiveView::Party);
        assert!(app.sidebar_open);
        handle_key(&mut app, press(KeyCode::Char('b')), &tx);
        assert!(!app.sidebar_open);

        // Ctrl+K opens Quick Jump -> typing "Rooms" -> Enter switches to Rooms
        handle_key(&mut app, ctrl('k'), &tx);
        assert!(matches!(app.overlay, OverlayState::QuickJump { .. }));
        for c in "rooms".chars() {
            handle_key(&mut app, press(KeyCode::Char(c)), &tx);
        }
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        assert_eq!(app.active_view, ActiveView::Rooms);

        // 'n' opens NewTask composer -> Tab bumps priority P2->P3 -> Enter sends CreateTask
        handle_key(&mut app, press(KeyCode::Char('n')), &tx);
        assert!(matches!(
            app.overlay,
            OverlayState::Composer {
                kind: ComposerKind::NewTask,
                priority: 2,
                ..
            }
        ));
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        for c in "Ship TUI".chars() {
            handle_key(&mut app, press(KeyCode::Char(c)), &tx);
        }
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        let mut saw_create = false;
        while let Ok(cmd) = rx.try_recv() {
            if let EngineCmd::ExecuteAction(TuiAction::CreateTask { title, priority }) = cmd {
                assert_eq!(title, "Ship TUI");
                assert_eq!(priority, 3);
                saw_create = true;
            }
        }
        assert!(saw_create);

        // 'L' triggers RAM-only human step-up
        handle_key(&mut app, press(KeyCode::Char('L')), &tx);
        assert!(matches!(
            rx.try_recv(),
            Ok(EngineCmd::StartHumanStepUp { .. })
        ));

        // '?' opens Help overlay, Esc closes it
        handle_key(&mut app, press(KeyCode::Char('?')), &tx);
        assert_eq!(app.overlay, OverlayState::Help);
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert_eq!(app.overlay, OverlayState::None);
    }

    #[test]
    fn mentions_tab_navigation_ack_and_reply() {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        app.active_view = ActiveView::Inbox;
        // Tab from Blocking lands on Mentions (mentions are their own category, #147).
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(app.inbox_tier, InboxTierTab::Mentions);
        assert_eq!(app.inbox_state.selected(), Some(0));
        // j stays in bounds of the single mention.
        handle_key(&mut app, press(KeyCode::Char('j')), &tx);
        assert_eq!(app.inbox_state.selected(), Some(0));
        // c focuses the docked inline reply bar for the mention's thread (no floating modal, #149).
        handle_key(&mut app, press(KeyCode::Char('c')), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        assert!(app.inline_composer.focused);
        assert!(matches!(
            app.active_inline_reply_target(),
            Some(InlineReplyTarget::Thread { ref thread_id, .. }) if thread_id == "thr_planning"
        ));
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert!(!app.inline_composer.focused);
        // y acknowledges the selected mention.
        while rx.try_recv().is_ok() {}
        handle_key(&mut app, press(KeyCode::Char('y')), &tx);
        let mut acked = None;
        while let Ok(cmd) = rx.try_recv() {
            if let EngineCmd::ExecuteAction(TuiAction::AckInboxItem { item_id }) = cmd {
                acked = Some(item_id);
            }
        }
        assert_eq!(acked.as_deref(), Some("ibx_1"));
    }

    #[test]
    fn keyboard_reaches_and_scrolls_the_inspector_pane() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('3')), &tx);
        assert_eq!(app.active_view, ActiveView::Inbox);
        assert_eq!(app.focus, FocusZone::MainList);

        // Right / l / Enter move focus into the question inspector.
        handle_key(&mut app, press(KeyCode::Right), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        // j/k now scroll the inspector instead of the (single-row) list.
        handle_key(&mut app, press(KeyCode::Char('j')), &tx);
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert_eq!(app.inspector_scroll, 2);
        handle_key(&mut app, press(KeyCode::Char('k')), &tx);
        assert_eq!(app.inspector_scroll, 1);
        handle_key(&mut app, press(KeyCode::Char('g')), &tx);
        assert_eq!(app.inspector_scroll, 0);
        // Esc / Left / h return to the list.
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        handle_key(&mut app, press(KeyCode::Char('h')), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        handle_key(&mut app, press(KeyCode::Char('l')), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        // Left from the list goes to the project sidebar, Right comes back.
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(app.focus, FocusZone::SidebarProjects);
        handle_key(&mut app, press(KeyCode::Right), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        // Actions still work while the inspector is focused.
        handle_key(&mut app, press(KeyCode::Right), &tx);
        handle_key(&mut app, press(KeyCode::Char('a')), &tx);
        assert!(matches!(
            app.overlay,
            OverlayState::Composer {
                kind: ComposerKind::AnswerQuestion { .. },
                ..
            }
        ));
    }

    #[test]
    fn chat_panes_scroll_up_into_history() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        assert_eq!(app.active_view, ActiveView::Rooms);
        handle_key(&mut app, press(KeyCode::Right), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        // Messages are bottom-anchored: k / Up / PgUp reveal older messages.
        handle_key(&mut app, press(KeyCode::Char('k')), &tx);
        handle_key(&mut app, press(KeyCode::Up), &tx);
        assert_eq!(app.inspector_scroll, 2);
        handle_key(&mut app, press(KeyCode::Char('j')), &tx);
        assert_eq!(app.inspector_scroll, 1);
        handle_key(&mut app, press(KeyCode::PageUp), &tx);
        assert_eq!(app.inspector_scroll, 6);
        handle_key(&mut app, press(KeyCode::PageDown), &tx);
        assert_eq!(app.inspector_scroll, 1);
        handle_key(&mut app, press(KeyCode::Char('G')), &tx);
        assert_eq!(app.inspector_scroll, 0, "G jumps to the newest message");
    }

    #[test]
    fn mouse_wheel_scrolls_the_pane_under_the_pointer() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        app.active_view = ActiveView::Inbox;
        app.register_click(Rect::new(80, 5, 40, 20), ClickTarget::SelectSecondaryRow(0));
        let wheel = |kind, column| MouseEvent {
            kind,
            column,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, wheel(MouseEventKind::ScrollDown, 90), &tx);
        handle_mouse(&mut app, wheel(MouseEventKind::ScrollDown, 90), &tx);
        assert_eq!(
            app.inspector_scroll, 6,
            "wheel over the inspector scrolls it"
        );
        handle_mouse(&mut app, wheel(MouseEventKind::ScrollUp, 90), &tx);
        assert_eq!(app.inspector_scroll, 3);
        handle_mouse(&mut app, wheel(MouseEventKind::ScrollDown, 10), &tx);
        assert_eq!(
            app.inspector_scroll, 3,
            "wheel over the list leaves the inspector alone"
        );
    }

    #[test]
    fn mouse_click_regions_and_human_step_up_requirements() {
        let (tx, _rx) = mpsc::channel();
        let mut app = TuiApp::new(false);
        app.register_click(
            Rect::new(0, 5, 20, 1),
            ClickTarget::SelectView(ActiveView::Timeline),
        );
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, click, &tx);
        assert_eq!(app.active_view, ActiveView::Timeline);

        assert!(
            TuiAction::AnswerQuestion {
                question_id: "q_1".into(),
                code: "Q1".into(),
                summary: "Yes".into(),
            }
            .requires_human_step_up()
        );
        assert!(
            TuiAction::SetProjectPaused {
                paused: true,
                reason: None,
            }
            .requires_human_step_up()
        );
        assert!(
            !TuiAction::CreateTask {
                title: "t".into(),
                priority: 2,
            }
            .requires_human_step_up()
        );
    }

    #[test]
    fn inline_reply_bar_single_line_and_multiline_toggle() {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        assert_eq!(app.active_view, ActiveView::Rooms);
        while rx.try_recv().is_ok() {}

        // Default is single-line: typing + Enter sends immediately.
        handle_key(&mut app, press(KeyCode::Char('c')), &tx);
        assert!(app.inline_composer.focused);
        assert!(!app.inline_composer.multiline);
        assert_eq!(app.overlay, OverlayState::None);
        for ch in "Hello room".chars() {
            handle_key(&mut app, press(KeyCode::Char(ch)), &tx);
        }
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert!(!app.inline_composer.focused);
        let mut sent = None;
        while let Ok(cmd) = rx.try_recv() {
            if let EngineCmd::ExecuteAction(TuiAction::PostThreadMessage { thread_id, body }) = cmd
            {
                sent = Some((thread_id, body));
            }
        }
        assert_eq!(
            sent,
            Some(("thr_planning".to_string(), "Hello room".to_string()))
        );

        // Toggle multiline with Ctrl+E: Enter inserts newline, Ctrl+S sends.
        handle_key(&mut app, press(KeyCode::Char('c')), &tx);
        handle_key(&mut app, ctrl('e'), &tx);
        assert!(app.inline_composer.multiline);
        for ch in "line 1".chars() {
            handle_key(&mut app, press(KeyCode::Char(ch)), &tx);
        }
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        for ch in "line 2".chars() {
            handle_key(&mut app, press(KeyCode::Char(ch)), &tx);
        }
        // Esc blurs but preserves draft.
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert!(!app.inline_composer.focused);
        assert_eq!(
            app.inline_composer.draft("thread:thr_planning"),
            "line 1\nline 2"
        );
        // Re-focusing restores multiline draft; Ctrl+S sends it.
        handle_key(&mut app, press(KeyCode::Char('c')), &tx);
        assert!(app.inline_composer.multiline);
        handle_key(&mut app, ctrl('s'), &tx);
        let mut sent_multi = None;
        while let Ok(cmd) = rx.try_recv() {
            if let EngineCmd::ExecuteAction(TuiAction::PostThreadMessage { body, .. }) = cmd {
                sent_multi = Some(body);
            }
        }
        assert_eq!(sent_multi.as_deref(), Some("line 1\nline 2"));
    }

    #[test]
    fn opening_unread_thread_in_rooms_clears_unread_and_acks_on_server() {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        // Fixture starts with unacked mention ibx_1 on thr_planning.
        assert_eq!(app.mention_count(), 1);
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        assert_eq!(app.active_view, ActiveView::Rooms);
        assert_eq!(
            app.mention_count(),
            0,
            "unread thread inbox item cleared locally immediately"
        );
        let mut acked_ids = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let EngineCmd::AckInboxItems { item_ids } = cmd {
                acked_ids.extend(item_ids);
            }
        }
        assert!(
            acked_ids.contains(&"ibx_1".to_string()),
            "server ack command sent for ibx_1, got {acked_ids:?}"
        );
    }

    #[test]
    fn mouse_wheel_over_composer_or_focused_thread_never_jumps_threads() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        app.focus = FocusZone::MainSecondary;
        app.register_click(Rect::new(70, 20, 40, 3), ClickTarget::FocusInlineComposer);
        let wheel_up_composer = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 75,
            row: 21,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, wheel_up_composer, &tx);
        assert_eq!(
            app.inspector_scroll, 3,
            "scrolling over docked reply bar scrolls the thread messages"
        );
        assert_eq!(app.thread_state.selected(), Some(0));
    }

    #[test]
    fn accept_pick_requires_enter_confirmation_and_blocks_double_submit() {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('3')), &tx);
        assert_eq!(app.active_view, ActiveView::Inbox);
        while rx.try_recv().is_ok() {}

        // Bare 'y' opens confirmation modal; does NOT send AnswerQuestion yet.
        handle_key(&mut app, press(KeyCode::Char('y')), &tx);
        assert!(matches!(
            app.overlay,
            OverlayState::ConfirmAcceptPick { .. }
        ));
        assert!(
            rx.try_recv().is_err(),
            "bare 'y' must not answer immediately"
        );

        // Pressing 'y', 'e', 's' inside the modal does NOT accidentally confirm.
        for ch in ['y', 'e', 's'] {
            handle_key(&mut app, press(KeyCode::Char(ch)), &tx);
        }
        assert!(matches!(
            app.overlay,
            OverlayState::ConfirmAcceptPick { .. }
        ));
        assert!(
            rx.try_recv().is_err(),
            "repeating y/typing yes must not confirm"
        );

        // Only explicit Enter confirms and marks question in-flight.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        let mut answers = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let EngineCmd::ExecuteAction(TuiAction::AnswerQuestion { question_id, .. }) = cmd {
                answers.push(question_id);
            }
        }
        assert_eq!(answers.len(), 1, "exactly one AnswerQuestion dispatched");
        assert!(app.pending_question_ids.contains(&answers[0]));

        // Pressing 'y' again while in-flight is ignored.
        handle_key(&mut app, press(KeyCode::Char('y')), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        assert!(rx.try_recv().is_err());
    }

    /// #general with `thr_misc` (newest, listed first) and `thr_planning` (older).
    fn two_thread_snapshot(app: &TuiApp, planning_ts: i64) -> state::TuiSnapshot {
        use crate::tui::views::test_support::NOW;
        let mut snap = app.snapshot.clone().expect("fixture snapshot");
        let planning = snap
            .threads
            .iter_mut()
            .find(|t| t.id.0 == "thr_planning")
            .expect("planning thread");
        planning.last_message_at_ms = Some(planning_ts);
        let mut misc = planning.clone();
        misc.id = estado_core::ids::ThreadId("thr_misc".into());
        misc.title = "misc".into();
        misc.last_message_at_ms = Some(NOW - 10_000);
        snap.threads.push(misc);
        snap
    }

    fn selected_thread_id(app: &TuiApp) -> Option<String> {
        app.selected_thread().map(|t| t.id.0.clone())
    }

    /// #168: a new message in another thread of the same room re-sorts the thread list; the
    /// open thread must stay open (keyed by thread id, not list index) and so must the reply
    /// target, or the next reply is posted into the wrong thread.
    #[test]
    fn new_message_in_another_thread_keeps_the_open_thread_and_reply_target() {
        use crate::tui::views::test_support::NOW;
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        let snap = two_thread_snapshot(&app, NOW - 50_000);
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        assert_eq!(app.active_view, ActiveView::Rooms);
        app.thread_state.select(Some(0));
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_misc"));
        apply_engine_event(
            &mut app,
            EngineEvent::ThreadLoaded {
                thread_id: "thr_misc".into(),
                messages: Vec::new(),
                subscriptions: Vec::new(),
            },
            &tx,
        );
        while rx.try_recv().is_ok() {}

        // Another agent posts in planning: planning now sorts above misc.
        let snap = two_thread_snapshot(&app, NOW - 1_000);
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);

        assert_eq!(
            selected_thread_id(&app).as_deref(),
            Some("thr_misc"),
            "open thread must not silently switch to the thread that got the new message"
        );
        assert!(matches!(
            app.active_inline_reply_target(),
            Some(InlineReplyTarget::Thread { ref thread_id, .. }) if thread_id == "thr_misc"
        ));
        while let Ok(cmd) = rx.try_recv() {
            assert!(
                !matches!(cmd, EngineCmd::LoadThread { ref thread_id } if thread_id == "thr_planning"),
                "must not load planning into the open pane"
            );
        }
    }

    /// #168: a late `ThreadLoaded` for a thread the user already left must not clear (and ack)
    /// that thread's unread items, nor change which thread the Rooms pane shows.
    #[test]
    fn late_thread_load_for_another_thread_does_not_mark_it_read() {
        use crate::tui::views::test_support::NOW;
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        let snap = two_thread_snapshot(&app, NOW - 50_000);
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);
        app.active_view = ActiveView::Rooms;
        app.thread_state.select(Some(0));
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_misc"));
        assert_eq!(
            app.mention_count(),
            1,
            "fixture: unread mention on thr_planning"
        );
        while rx.try_recv().is_ok() {}

        apply_engine_event(
            &mut app,
            EngineEvent::ThreadLoaded {
                thread_id: "thr_planning".into(),
                messages: Vec::new(),
                subscriptions: Vec::new(),
            },
            &tx,
        );

        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_misc"));
        assert_eq!(
            app.mention_count(),
            1,
            "planning is not open; keep it unread"
        );
        while let Ok(cmd) = rx.try_recv() {
            assert!(
                !matches!(cmd, EngineCmd::AckInboxItems { .. }),
                "must not ack items of a thread that is not open"
            );
        }
    }

    /// #169: an expired RAM human session clears the "human active" indicator and shows one
    /// plain-language status line instead of a raw `HTTP 401` error banner.
    #[test]
    fn expired_human_session_shows_one_line_notice_not_a_401_banner() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        app.servers[0].human_handle = Some("maya".into());
        apply_engine_event(
            &mut app,
            EngineEvent::HumanSessionExpired { server_idx: 0 },
            &tx,
        );
        assert_eq!(app.servers[0].human_handle, None);
        assert_eq!(app.last_error, None, "no raw 401 banner");
        assert_eq!(
            app.status_banner.as_ref().map(|(m, _)| m.as_str()),
            Some(HUMAN_SESSION_EXPIRED_NOTICE)
        );
        assert!(!HUMAN_SESSION_EXPIRED_NOTICE.contains('\n'));
    }
}
