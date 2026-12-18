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
    ActiveView, BoardInspectorTab, BoardRow, ClickTarget, ComposerKind, ENTITY_THREADS_VIRTUAL_ID,
    FocusZone, InboxTierTab, InlineReplyTarget, JumpTarget, OverlayState, TuiApp,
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
                Event::Resize(width, height) => app.set_viewport(width, height),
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
            app.pending_select = None;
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
        EngineEvent::Created(created) => {
            app.pending_select = Some(created);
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
            app.ensure_focus_visible();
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
            answer_selected_question(app);
        }
        // `A` toggles show-all everywhere; `a` still does outside Needs You (#159).
        KeyCode::Char('a') | KeyCode::Char('A') => {
            let before = app.selected_item_key();
            app.show_all = !app.show_all;
            app.clamp_all_selections();
            app.reset_scroll_if_selection_changed(before.as_deref());
            request_active_lazy_details(app, cmd_tx);
        }
        KeyCode::Char(c @ '1'..='7') => {
            if let Some(v) = ActiveView::from_key_num(c) {
                switch_view(app, v, cmd_tx);
            }
        }
        KeyCode::Char('[') => {
            if app.sidebar_visible() {
                app.focus = FocusZone::SidebarProjects;
            }
        }
        KeyCode::Char(']') => {
            app.focus = FocusZone::MainList;
        }
        KeyCode::Tab => cycle_tab(app, true, cmd_tx),
        KeyCode::BackTab => cycle_tab(app, false, cmd_tx),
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
        // Rooms: n starts a thread in the selected room, N creates a room (#164).
        KeyCode::Char('n') if app.active_view == ActiveView::Rooms => {
            open_new_thread_composer(app);
        }
        KeyCode::Char('N') if app.active_view == ActiveView::Rooms => {
            app.overlay = OverlayState::Composer {
                kind: ComposerKind::NewRoom,
                input: String::new(),
                priority: 0,
                hint: room_slug_hint(""),
            };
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

/// Spatial focus model (#148, #159). Columns run left to right: sidebar (when drawn) → Rooms
/// (Rooms view only) → list / Threads → details / Messages. ←/h and →/l move one column, Esc
/// steps back one column (Messages → Threads → Rooms), Enter opens (room → its threads, list row
/// → details, Rooms thread → its reply box). ↑/↓ and j/k move within the focused column: they
/// change room in the Rooms column and scroll the details / Messages pane, where g/G jump to its
/// start / end. Returns `true` when the key was consumed.
fn handle_focus_navigation(app: &mut TuiApp, code: KeyCode, cmd_tx: &Sender<EngineCmd>) -> bool {
    let rooms = app.active_view == ActiveView::Rooms;
    match (app.focus, code) {
        (FocusZone::SidebarProjects, KeyCode::Right | KeyCode::Char('l') | KeyCode::Esc) => {
            app.focus = if rooms {
                FocusZone::RoomsList
            } else {
                FocusZone::MainList
            };
        }
        (FocusZone::RoomsList, KeyCode::Left | KeyCode::Char('h')) => {
            if app.sidebar_visible() {
                app.focus = FocusZone::SidebarProjects;
            }
        }
        (FocusZone::RoomsList, KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter) => {
            app.focus = FocusZone::MainList;
        }
        // Nothing behind the Rooms column: Esc never jumps into the sidebar.
        (FocusZone::RoomsList, KeyCode::Esc) => {}
        (FocusZone::RoomsList, KeyCode::Down | KeyCode::Char('j')) => step_room(app, 1, cmd_tx),
        (FocusZone::RoomsList, KeyCode::Up | KeyCode::Char('k')) => step_room(app, -1, cmd_tx),
        (FocusZone::RoomsList, KeyCode::Char('g') | KeyCode::Home) => select_room(app, 0, cmd_tx),
        (FocusZone::RoomsList, KeyCode::Char('G') | KeyCode::End) => {
            let last = app.room_entries().len().saturating_sub(1);
            select_room(app, last, cmd_tx);
        }
        (FocusZone::MainList, KeyCode::Enter) if rooms => open_selected_thread(app, cmd_tx),
        (FocusZone::MainList, KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter)
            if app.active_view.has_inspector() =>
        {
            app.focus = FocusZone::MainSecondary;
            request_active_lazy_details(app, cmd_tx);
        }
        (FocusZone::MainList, KeyCode::Left | KeyCode::Char('h') | KeyCode::Esc) if rooms => {
            app.focus = FocusZone::RoomsList;
        }
        (FocusZone::MainList, KeyCode::Left | KeyCode::Char('h')) if app.sidebar_visible() => {
            app.focus = FocusZone::SidebarProjects;
        }
        (FocusZone::MainSecondary, KeyCode::Left | KeyCode::Char('h') | KeyCode::Esc) => {
            app.focus = FocusZone::MainList;
        }
        (FocusZone::MainSecondary, KeyCode::Enter) if rooms => focus_inline_reply_composer(app),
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

/// Tab / Shift+Tab walk the same axis in both directions (#159): Board inspector tabs, Inbox
/// categories, Rooms columns (wrapping Rooms → Threads → Messages), otherwise views. With the
/// sidebar focused both simply return to the main list.
fn cycle_tab(app: &mut TuiApp, forward: bool, cmd_tx: &Sender<EngineCmd>) {
    if app.focus == FocusZone::SidebarProjects {
        app.focus = FocusZone::MainList;
        return;
    }
    match app.active_view {
        ActiveView::Board => {
            app.board_inspector_tab = if forward {
                app.board_inspector_tab.next()
            } else {
                app.board_inspector_tab.prev()
            };
            app.inspector_scroll = 0;
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Inbox => {
            let before = app.selected_item_key();
            app.inbox_tier = if forward {
                app.inbox_tier.next()
            } else {
                app.inbox_tier.prev()
            };
            app.clamp_all_selections();
            app.reset_scroll_if_selection_changed(before.as_deref());
            request_active_lazy_details(app, cmd_tx);
        }
        ActiveView::Rooms => {
            const COLUMNS: [FocusZone; 3] = [
                FocusZone::RoomsList,
                FocusZone::MainList,
                FocusZone::MainSecondary,
            ];
            let i = COLUMNS.iter().position(|z| *z == app.focus).unwrap_or(1);
            let n = COLUMNS.len();
            app.focus = COLUMNS[if forward {
                (i + 1) % n
            } else {
                (i + n - 1) % n
            }];
            request_active_lazy_details(app, cmd_tx);
        }
        _ => {
            let view = if forward {
                app.active_view.next()
            } else {
                app.active_view.prev()
            };
            switch_view(app, view, cmd_tx);
        }
    }
}

/// Select room `idx` (clamped), open its first thread and load it (#159).
fn select_room(app: &mut TuiApp, idx: usize, cmd_tx: &Sender<EngineCmd>) {
    let len = app.room_entries().len();
    if len == 0 {
        return;
    }
    let idx = idx.min(len - 1);
    if idx == app.room_idx {
        return;
    }
    let before = app.selected_item_key();
    app.room_idx = idx;
    app.thread_state.select(Some(0));
    app.clamp_all_selections();
    app.reset_scroll_if_selection_changed(before.as_deref());
    request_active_lazy_details(app, cmd_tx);
}

fn step_room(app: &mut TuiApp, delta: isize, cmd_tx: &Sender<EngineCmd>) {
    let target = app.room_idx.saturating_add_signed(delta);
    select_room(app, target, cmd_tx);
}

fn in_virtual_room(app: &TuiApp) -> bool {
    app.active_room_id().as_deref() == Some(ENTITY_THREADS_VIRTUAL_ID)
}

/// Enter on a thread: open its messages with the reply box focused, ready to type (#159).
fn open_selected_thread(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    if app.selected_thread().is_none() {
        app.set_status(if in_virtual_room(app) {
            "No task or question discussions yet."
        } else {
            "No threads in this room yet: press n to start one."
        });
        return;
    }
    app.focus = FocusZone::MainSecondary;
    request_active_lazy_details(app, cmd_tx);
    focus_inline_reply_composer(app);
}

/// `n` in Rooms: compose a new thread for the selected room. The virtual Tasks & Items room only
/// collects task / question discussions, so it gets a hint instead (#164).
fn open_new_thread_composer(app: &mut TuiApp) {
    let entries = app.room_entries();
    let Some((room_id, room_label, _)) = entries
        .get(app.room_idx.min(entries.len().saturating_sub(1)))
        .cloned()
    else {
        return;
    };
    if room_id == ENTITY_THREADS_VIRTUAL_ID {
        app.set_status(
            "Tasks & Items only holds task and question discussions: pick a room (N creates one).",
        );
        return;
    }
    let hint = format!("Starts a thread in {room_label}; you type its first message next.");
    app.overlay = OverlayState::Composer {
        kind: ComposerKind::NewThread {
            room_id,
            room_label,
        },
        input: String::new(),
        priority: 0,
        hint,
    };
}

/// Live slug preview for the new-room composer (#164).
fn room_slug_hint(name: &str) -> String {
    if name.trim().is_empty() {
        "The room slug is derived from its name.".to_string()
    } else {
        format!("Slug: #{}", state::room_slug(name))
    }
}

/// `a` in Needs You answers the selected open question, or says why it can't (#159).
fn answer_selected_question(app: &mut TuiApp) {
    let Some(q) = app.selected_question() else {
        app.set_status(if app.inbox_tier == InboxTierTab::Blocking {
            "No question selected to answer."
        } else {
            "a answers questions: Tab to Blocking and select an open question."
        });
        return;
    };
    let code = format!("Q{}", q.num);
    if q.state != QuestionState::Open {
        let msg = format!("{code} is {}: nothing to answer.", q.state.as_str());
        app.set_status(msg);
        return;
    }
    if app.pending_question_ids.contains(&q.id.0) {
        app.set_status(format!("Already answering {code}…"));
        return;
    }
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
        // One-line reply: ↑/↓ scroll the chat above, like a chat app (#159).
        KeyCode::Up => scroll_inspector(app, -1),
        KeyCode::Down => scroll_inspector(app, 1),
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
                if kind == ComposerKind::NewRoom {
                    hint = room_slug_hint(&input);
                }
                app.overlay = OverlayState::Composer {
                    kind,
                    input,
                    priority,
                    hint,
                };
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.push(c);
                if kind == ComposerKind::NewRoom {
                    hint = room_slug_hint(&input);
                }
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
                    ComposerKind::NewThread { room_id, .. } => TuiAction::CreateThread {
                        room_id,
                        title: trimmed,
                    },
                    ComposerKind::NewRoom => TuiAction::CreateRoom {
                        slug: state::room_slug(&trimmed),
                        name: trimmed,
                    },
                };
                let _ = cmd_tx.send(EngineCmd::ExecuteAction(action));
            }
            _ => {}
        },
    }
}

fn apply_jump_target(app: &mut TuiApp, target: JumpTarget, cmd_tx: &Sender<EngineCmd>) {
    let before = app.selected_item_key();
    jump_to(app, target, cmd_tx);
    app.ensure_focus_visible();
    app.reset_scroll_if_selection_changed(before.as_deref());
}

fn jump_to(app: &mut TuiApp, target: JumpTarget, cmd_tx: &Sender<EngineCmd>) {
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
            // Select the thread's room and row, then open its messages (#159).
            app.active_view = ActiveView::Rooms;
            app.inline_composer.focused = false;
            let room_id = app.snapshot.as_ref().and_then(|s| {
                s.threads.iter().find(|t| t.id.0 == tid).map(|t| {
                    t.room_id
                        .as_ref()
                        .map_or_else(|| ENTITY_THREADS_VIRTUAL_ID.to_string(), |r| r.0.clone())
                })
            });
            if let Some(rid) = room_id
                && let Some(ri) = app.room_entries().iter().position(|(id, _, _)| *id == rid)
            {
                app.room_idx = ri;
                if let Some(ti) = app.visible_threads().iter().position(|t| t.id.0 == tid) {
                    app.thread_state.select(Some(ti));
                }
            }
            app.clamp_all_selections();
            if app.selected_thread().is_some_and(|t| t.id.0 == tid) {
                app.focus = FocusZone::MainSecondary;
            } else {
                app.focus = FocusZone::MainList;
                app.set_status("That thread isn't in this project's rooms.");
            }
            request_active_lazy_details(app, cmd_tx);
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
    let before = app.selected_item_key();
    step_selection(app, delta, cmd_tx);
    app.reset_scroll_if_selection_changed(before.as_deref());
}

fn step_selection(app: &mut TuiApp, delta: isize, cmd_tx: &Sender<EngineCmd>) {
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
    let before = app.selected_item_key();
    select_extreme(app, to_end, cmd_tx);
    app.reset_scroll_if_selection_changed(before.as_deref());
}

fn select_extreme(app: &mut TuiApp, to_end: bool, cmd_tx: &Sender<EngineCmd>) {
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
                    let before = app.selected_item_key();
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
                    app.reset_scroll_if_selection_changed(before.as_deref());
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
                    let before = app.selected_item_key();
                    app.inbox_tier = tier;
                    app.clamp_all_selections();
                    app.reset_scroll_if_selection_changed(before.as_deref());
                    request_active_lazy_details(app, cmd_tx);
                }
                ClickTarget::SelectRoom(idx) => {
                    app.focus = FocusZone::RoomsList;
                    select_room(app, idx, cmd_tx);
                }
                ClickTarget::SelectThread(idx) => {
                    app.focus = FocusZone::MainList;
                    let before = app.selected_item_key();
                    app.thread_state.select(Some(idx));
                    app.clamp_all_selections();
                    app.reset_scroll_if_selection_changed(before.as_deref());
                    request_active_lazy_details(app, cmd_tx);
                }
                ClickTarget::ToggleSidebar => {
                    app.sidebar_open = !app.sidebar_open;
                    app.ensure_focus_visible();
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

        // 'n' (outside Rooms, where it starts a thread) opens NewTask composer -> Tab bumps
        // priority P2->P3 -> Enter sends CreateTask
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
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

    // -- #159: spatial focus model -------------------------------------------------------------

    fn shift_tab() -> KeyEvent {
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)
    }

    fn drain(rx: &mpsc::Receiver<EngineCmd>) -> Vec<EngineCmd> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            out.push(cmd);
        }
        out
    }

    fn loaded_threads(cmds: &[EngineCmd]) -> Vec<String> {
        cmds.iter()
            .filter_map(|c| match c {
                EngineCmd::LoadThread { thread_id } => Some(thread_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Fixture plus a second room `#random` with one thread, so the Rooms column has two real
    /// rooms (#general, #random) followed by the virtual "Tasks & Items" room.
    fn two_room_app() -> TuiApp {
        use estado_core::ids::{RoomId, ThreadId};
        let mut app = crate::tui::views::test_support::app();
        let mut snap = app.snapshot.clone().expect("fixture snapshot");
        let mut room = snap.rooms[0].clone();
        room.id = RoomId("rm_random".into());
        room.slug = "random".into();
        room.name = "Random".into();
        room.coordinator_watch = false;
        snap.rooms.push(room);
        let mut th = snap
            .threads
            .iter()
            .find(|t| t.id.0 == "thr_planning")
            .expect("planning thread")
            .clone();
        th.id = ThreadId("thr_random".into());
        th.room_id = Some(RoomId("rm_random".into()));
        th.title = "random chatter".into();
        snap.threads.push(th);
        app.apply_snapshot(snap);
        app
    }

    #[test]
    fn rooms_view_moves_between_columns_with_arrows_enter_and_esc() {
        let (tx, rx) = mpsc::channel();
        let mut app = two_room_app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        assert_eq!(app.active_view, ActiveView::Rooms);
        assert_eq!(app.focus, FocusZone::MainList, "Rooms opens on Threads");
        drain(&rx);

        // ← from Threads lands on the Rooms column; ↓/↑ change room and load its first thread.
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(app.focus, FocusZone::RoomsList);
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert_eq!(app.room_idx, 1);
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_random"));
        assert_eq!(loaded_threads(&drain(&rx)), vec!["thr_random".to_string()]);
        handle_key(&mut app, press(KeyCode::Char('k')), &tx);
        assert_eq!(app.room_idx, 0);
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_planning"));
        handle_key(&mut app, press(KeyCode::Char('j')), &tx);
        assert_eq!(app.room_idx, 1);
        handle_key(&mut app, press(KeyCode::Up), &tx);
        assert_eq!(app.room_idx, 0);

        // Enter on a room opens its threads; Enter on a thread opens the chat ready to type.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        assert!(app.inline_composer.focused, "reply box focused on Enter");
        assert!(matches!(
            app.active_inline_reply_target(),
            Some(InlineReplyTarget::Thread { ref thread_id, .. }) if thread_id == "thr_planning"
        ));
        // While typing a one-line reply, ↑/↓ scroll the chat above it.
        handle_key(&mut app, press(KeyCode::Up), &tx);
        handle_key(&mut app, press(KeyCode::Up), &tx);
        assert_eq!(app.inspector_scroll, 2);
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert_eq!(app.inspector_scroll, 1);
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert!(app.inline_composer.focused);

        // Esc inside the reply box only unfocuses it, then steps back one column at a time.
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert!(!app.inline_composer.focused);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        handle_key(&mut app, press(KeyCode::Up), &tx);
        assert_eq!(app.inspector_scroll, 1, "↑ in Messages scrolls to older");
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert_eq!(app.focus, FocusZone::RoomsList);
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert_eq!(
            app.focus,
            FocusZone::RoomsList,
            "nothing behind the Rooms column"
        );

        // ←/→ walk Sidebar ⇄ Rooms ⇄ Threads ⇄ Messages one column at a time.
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(app.focus, FocusZone::SidebarProjects);
        handle_key(&mut app, press(KeyCode::Right), &tx);
        assert_eq!(app.focus, FocusZone::RoomsList);
        handle_key(&mut app, press(KeyCode::Char('l')), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        handle_key(&mut app, press(KeyCode::Right), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        assert!(
            !app.inline_composer.focused,
            "→ focuses the column, not the reply box"
        );
        handle_key(&mut app, press(KeyCode::Char('h')), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        // ↓ in Threads changes thread only within the room.
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert_eq!(app.room_idx, 0);
    }

    #[test]
    fn clicking_a_room_focuses_the_rooms_column() {
        let (tx, _rx) = mpsc::channel();
        let mut app = two_room_app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        app.register_click(Rect::new(30, 4, 20, 1), ClickTarget::SelectRoom(1));
        app.register_click(Rect::new(60, 4, 20, 1), ClickTarget::SelectThread(0));
        let click = |column| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, click(35), &tx);
        assert_eq!(app.focus, FocusZone::RoomsList);
        assert_eq!(app.room_idx, 1);
        handle_mouse(&mut app, click(65), &tx);
        assert_eq!(
            app.focus,
            FocusZone::MainList,
            "clicking a thread focuses Threads"
        );
    }

    #[test]
    fn tab_and_shift_tab_move_along_the_same_axis_in_every_view() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();

        // Board: inspector tabs.
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(app.board_inspector_tab, BoardInspectorTab::Capsule);
        handle_key(&mut app, shift_tab(), &tx);
        assert_eq!(app.board_inspector_tab, BoardInspectorTab::Details);
        handle_key(&mut app, shift_tab(), &tx);
        assert_eq!(app.board_inspector_tab, BoardInspectorTab::Chat);
        assert_eq!(
            app.active_view,
            ActiveView::Board,
            "Shift+Tab stays in Board"
        );

        // Inbox: categories.
        handle_key(&mut app, press(KeyCode::Char('3')), &tx);
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(app.inbox_tier, InboxTierTab::Mentions);
        handle_key(&mut app, shift_tab(), &tx);
        assert_eq!(app.inbox_tier, InboxTierTab::Blocking);
        handle_key(&mut app, shift_tab(), &tx);
        assert_eq!(app.inbox_tier, InboxTierTab::Background);
        assert_eq!(app.active_view, ActiveView::Inbox);

        // Rooms: columns, wrapping Rooms → Threads → Messages.
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(app.focus, FocusZone::RoomsList);
        handle_key(&mut app, shift_tab(), &tx);
        assert_eq!(app.focus, FocusZone::MainSecondary);
        handle_key(&mut app, shift_tab(), &tx);
        assert_eq!(app.focus, FocusZone::MainList);
        assert_eq!(app.room_idx, 0, "Tab no longer changes room");
        assert_eq!(app.active_view, ActiveView::Rooms);

        // Other views: next / previous view.
        handle_key(&mut app, press(KeyCode::Char('6')), &tx);
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(app.active_view, ActiveView::Party);
        handle_key(&mut app, shift_tab(), &tx);
        assert_eq!(app.active_view, ActiveView::Timeline);

        // Sidebar focused: both return to the main list without switching anything.
        for key in [press(KeyCode::Tab), shift_tab()] {
            app.focus = FocusZone::SidebarProjects;
            handle_key(&mut app, key, &tx);
            assert_eq!(app.focus, FocusZone::MainList);
            assert_eq!(app.active_view, ActiveView::Timeline);
        }
    }

    #[test]
    fn inbox_a_answers_or_explains_and_shift_a_toggles_all_everywhere() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('3')), &tx);

        // Not on an open question (Mentions category): say why instead of doing nothing.
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(app.inbox_tier, InboxTierTab::Mentions);
        app.status_banner = None;
        handle_key(&mut app, press(KeyCode::Char('a')), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        assert!(!app.show_all, "a never toggles the filter in Needs You");
        let hint = app.status_banner.as_ref().map(|(m, _)| m.clone());
        assert!(
            hint.as_deref().is_some_and(|m| m.contains("question")),
            "status hint expected, got {hint:?}"
        );

        // A toggles show-all in Needs You and in every other view.
        handle_key(&mut app, press(KeyCode::Char('A')), &tx);
        assert!(app.show_all);
        handle_key(&mut app, press(KeyCode::Char('A')), &tx);
        assert!(!app.show_all);
        for view in ['1', '2', '4', '5', '6', '7'] {
            handle_key(&mut app, press(KeyCode::Char(view)), &tx);
            handle_key(&mut app, press(KeyCode::Char('A')), &tx);
            assert!(app.show_all, "A toggles in view {view}");
            handle_key(&mut app, press(KeyCode::Char('A')), &tx);
            assert!(!app.show_all);
        }
        // `a` outside Needs You keeps toggling for compatibility.
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        handle_key(&mut app, press(KeyCode::Char('a')), &tx);
        assert!(app.show_all);
    }

    #[test]
    fn quick_jump_to_a_thread_opens_its_room_thread_and_messages() {
        let (tx, rx) = mpsc::channel();
        let mut app = two_room_app();
        app.overlay = OverlayState::QuickJump {
            query: "task".into(),
            results: vec![state::QuickJumpEntry {
                kind: "message".into(),
                label: "Task #138 chat".into(),
                detail: String::new(),
                target: JumpTarget::Thread("thr_task138".into()),
            }],
            selected: 0,
            loading: false,
        };
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.active_view, ActiveView::Rooms);
        assert_eq!(
            app.room_idx, 2,
            "the virtual Tasks & Items room holds entity threads"
        );
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_task138"));
        assert_eq!(app.focus, FocusZone::MainSecondary);
        assert!(loaded_threads(&drain(&rx)).contains(&"thr_task138".to_string()));

        // A thread in a real room selects that room.
        app.overlay = OverlayState::QuickJump {
            query: "random".into(),
            results: vec![state::QuickJumpEntry {
                kind: "message".into(),
                label: "random chatter".into(),
                detail: String::new(),
                target: JumpTarget::Thread("thr_random".into()),
            }],
            selected: 0,
            loading: false,
        };
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.room_idx, 1);
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_random"));
    }

    #[test]
    fn narrow_terminals_never_focus_a_hidden_pane() {
        let (tx, _rx) = mpsc::channel();
        let mut app = two_room_app();
        // 60 columns: the project sidebar is not drawn even though it is "open".
        app.set_viewport(60, 30);
        assert!(app.sidebar_open);
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(
            app.focus,
            FocusZone::MainList,
            "← refuses the hidden sidebar"
        );
        handle_key(&mut app, press(KeyCode::Char('[')), &tx);
        assert_eq!(
            app.focus,
            FocusZone::MainList,
            "[ refuses the hidden sidebar"
        );
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(app.focus, FocusZone::RoomsList);
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(app.focus, FocusZone::RoomsList);

        // Shrinking the terminal while the sidebar is focused moves focus back to the view.
        app.set_viewport(140, 40);
        handle_key(&mut app, press(KeyCode::Left), &tx);
        assert_eq!(app.focus, FocusZone::SidebarProjects);
        app.set_viewport(60, 30);
        assert_eq!(app.focus, FocusZone::MainList);

        // The Rooms column only exists in Rooms: a view switch by jump never strands focus there.
        app.focus = FocusZone::RoomsList;
        apply_jump_target(&mut app, JumpTarget::Decision("dec_44".into()), &tx);
        assert_eq!(app.active_view, ActiveView::Decisions);
        assert_eq!(app.focus, FocusZone::MainList);
    }

    // -- #164: create rooms and threads -------------------------------------------------------

    fn type_text(app: &mut TuiApp, text: &str, tx: &Sender<EngineCmd>) {
        for ch in text.chars() {
            handle_key(app, press(KeyCode::Char(ch)), tx);
        }
    }

    fn executed(cmds: Vec<EngineCmd>) -> Vec<TuiAction> {
        cmds.into_iter()
            .filter_map(|c| match c {
                EngineCmd::ExecuteAction(a) => Some(a),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn n_in_rooms_starts_a_thread_in_the_selected_room() {
        let (tx, rx) = mpsc::channel();
        let mut app = two_room_app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        drain(&rx);

        handle_key(&mut app, press(KeyCode::Char('n')), &tx);
        assert!(
            matches!(
                app.overlay,
                OverlayState::Composer {
                    kind: ComposerKind::NewThread { ref room_id, .. },
                    ..
                } if room_id == "rm_general"
            ),
            "new-thread composer for #general, got {:?}",
            app.overlay
        );
        type_text(&mut app, "Kickoff", &tx);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        let actions = executed(drain(&rx));
        assert!(
            matches!(
                actions.as_slice(),
                [TuiAction::CreateThread { room_id, title }]
                    if room_id == "rm_general" && title == "Kickoff"
            ),
            "{actions:?}"
        );

        // From the Rooms column, n targets whichever room is selected; Esc sends nothing.
        handle_key(&mut app, press(KeyCode::Left), &tx);
        handle_key(&mut app, press(KeyCode::Down), &tx);
        handle_key(&mut app, press(KeyCode::Char('n')), &tx);
        assert!(matches!(
            app.overlay,
            OverlayState::Composer {
                kind: ComposerKind::NewThread { ref room_id, .. },
                ..
            } if room_id == "rm_random"
        ));
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        assert!(executed(drain(&rx)).is_empty());

        // The virtual Tasks & Items room has no threads of its own: hint, no composer.
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert_eq!(
            app.active_room_id().as_deref(),
            Some(state::ENTITY_THREADS_VIRTUAL_ID)
        );
        app.status_banner = None;
        handle_key(&mut app, press(KeyCode::Char('n')), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        let hint = app.status_banner.as_ref().map(|(m, _)| m.clone());
        assert!(
            hint.as_deref().is_some_and(|m| m.contains("Tasks & Items")),
            "{hint:?}"
        );

        // Outside Rooms, n still creates a task.
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        handle_key(&mut app, press(KeyCode::Char('n')), &tx);
        assert!(matches!(
            app.overlay,
            OverlayState::Composer {
                kind: ComposerKind::NewTask,
                ..
            }
        ));
    }

    #[test]
    fn shift_n_in_rooms_creates_a_room_from_its_name() {
        let (tx, rx) = mpsc::channel();
        let mut app = two_room_app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        drain(&rx);
        handle_key(&mut app, press(KeyCode::Char('N')), &tx);
        assert!(matches!(
            app.overlay,
            OverlayState::Composer {
                kind: ComposerKind::NewRoom,
                ..
            }
        ));
        type_text(&mut app, "Release Planning!", &tx);
        let OverlayState::Composer { ref hint, .. } = app.overlay else {
            panic!("composer closed");
        };
        assert!(hint.contains("#release-planning"), "slug preview: {hint}");
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        let actions = executed(drain(&rx));
        assert!(
            matches!(
                actions.as_slice(),
                [TuiAction::CreateRoom { name, slug }]
                    if name == "Release Planning!" && slug == "release-planning"
            ),
            "{actions:?}"
        );

        // N is a Rooms key only.
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        handle_key(&mut app, press(KeyCode::Char('N')), &tx);
        assert_eq!(app.overlay, OverlayState::None);
    }

    /// `two_room_app`'s snapshot plus `extra` applied on top.
    fn snapshot_with(
        app: &TuiApp,
        extra: impl FnOnce(&mut state::TuiSnapshot),
    ) -> state::TuiSnapshot {
        let mut snap = app.snapshot.clone().expect("snapshot");
        extra(&mut snap);
        snap
    }

    #[test]
    fn created_thread_is_selected_with_its_reply_box_focused_after_the_next_snapshot() {
        use crate::tui::views::test_support::NOW;
        use estado_core::ids::{RoomId, ThreadId};
        let (tx, rx) = mpsc::channel();
        let mut app = two_room_app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        drain(&rx);

        apply_engine_event(
            &mut app,
            EngineEvent::Created(state::CreatedEntity::Thread {
                project_id: "prj_estado".into(),
                room_id: "rm_general".into(),
                thread_id: "thr_new".into(),
            }),
            &tx,
        );
        // A snapshot that doesn't have the thread yet changes nothing.
        let snap = snapshot_with(&app, |_| {});
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_planning"));

        let snap = snapshot_with(&app, |s| {
            let mut th = s.threads[0].clone();
            th.id = ThreadId("thr_new".into());
            th.room_id = Some(RoomId("rm_general".into()));
            th.title = "Kickoff".into();
            th.last_message_at_ms = None;
            th.created_at_ms = NOW - 120_000;
            s.threads.push(th);
        });
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap.clone())), &tx);
        assert_eq!(app.room_idx, 0);
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_new"));
        assert_eq!(app.focus, FocusZone::MainSecondary);
        assert!(
            app.inline_composer.focused,
            "ready to type the first message"
        );
        assert!(matches!(
            app.active_inline_reply_target(),
            Some(InlineReplyTarget::Thread { ref thread_id, .. }) if thread_id == "thr_new"
        ));
        assert!(loaded_threads(&drain(&rx)).contains(&"thr_new".to_string()));

        // Honoured once: later snapshots don't steal the selection back.
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        handle_key(&mut app, press(KeyCode::Up), &tx);
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_planning"));
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);
        assert_eq!(selected_thread_id(&app).as_deref(), Some("thr_planning"));
        assert!(!app.inline_composer.focused);
    }

    #[test]
    fn created_room_is_selected_after_the_next_snapshot() {
        use estado_core::ids::RoomId;
        let (tx, _rx) = mpsc::channel();
        let mut app = two_room_app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);

        // A room created in another project (switched away meanwhile) is ignored.
        apply_engine_event(
            &mut app,
            EngineEvent::Created(state::CreatedEntity::Room {
                project_id: "prj_other".into(),
                room_id: "rm_new".into(),
            }),
            &tx,
        );
        let with_room = |app: &TuiApp| {
            snapshot_with(app, |s| {
                if !s.rooms.iter().any(|r| r.id.0 == "rm_new") {
                    let mut room = s.rooms[0].clone();
                    room.id = RoomId("rm_new".into());
                    room.slug = "release-planning".into();
                    s.rooms.push(room);
                }
            })
        };
        let snap = with_room(&app);
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);
        assert_eq!(app.room_idx, 0);

        apply_engine_event(
            &mut app,
            EngineEvent::Created(state::CreatedEntity::Room {
                project_id: "prj_estado".into(),
                room_id: "rm_new".into(),
            }),
            &tx,
        );
        let snap = with_room(&app);
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);
        assert_eq!(app.active_room_id().as_deref(), Some("rm_new"));
        assert_eq!(app.focus, FocusZone::RoomsList);
    }

    #[test]
    fn inspector_scroll_resets_when_the_selected_item_changes() {
        use crate::tui::views::test_support::NOW;
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();

        // Inbox (Q71 open + Q70 answered with show-all).
        handle_key(&mut app, press(KeyCode::Char('3')), &tx);
        handle_key(&mut app, press(KeyCode::Char('A')), &tx);
        app.inspector_scroll = 7;
        handle_key(&mut app, press(KeyCode::Char('j')), &tx);
        assert_eq!(app.inbox_state.selected(), Some(1));
        assert_eq!(app.inspector_scroll, 0, "new question starts at the top");

        // Decisions (D44 + superseded D43 with show-all).
        handle_key(&mut app, press(KeyCode::Char('5')), &tx);
        app.inspector_scroll = 7;
        handle_key(&mut app, press(KeyCode::Char('G')), &tx);
        assert_eq!(app.decision_state.selected(), Some(1));
        assert_eq!(app.inspector_scroll, 0);

        // Board: g/G jumps reset too.
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        app.inspector_scroll = 7;
        handle_key(&mut app, press(KeyCode::Char('G')), &tx);
        assert_eq!(app.inspector_scroll, 0);

        // Rooms: another thread starts at the newest message.
        let snap = two_thread_snapshot(&app, NOW - 50_000);
        apply_engine_event(&mut app, EngineEvent::Snapshot(Box::new(snap)), &tx);
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        app.thread_state.select(Some(0));
        app.inspector_scroll = 7;
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert_eq!(app.thread_state.selected(), Some(1));
        assert_eq!(app.inspector_scroll, 0);
        // Same selection (no move possible at the end of the list): scroll is kept.
        app.inspector_scroll = 7;
        handle_key(&mut app, press(KeyCode::Down), &tx);
        assert_eq!(app.inspector_scroll, 7);
    }
}
