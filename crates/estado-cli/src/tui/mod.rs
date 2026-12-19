//! Interactive Mission Control Terminal App (`estado tui`, MS4: #136–#140).
//!
//! Strictly HTTP/SSE-only: launches from any folder using `~/.estado/v2/servers.json`,
//! streams live updates over `/v1/events/stream`, renders 7 full Mission Control views
//! with mouse & `Ctrl+K` quick-jump support, and executes interactive mutations with
//! RAM-only human step-up (`est_u_` never written to disk).

pub mod actions;
pub mod charts;
pub mod editor;
pub mod engine;
pub mod markdown;
pub mod overlays;
pub mod settings;
pub mod state;
pub mod text_input;
pub mod theme;
pub mod views;

#[cfg(test)]
mod parity_tests;

use crate::session::{CliError, CliResult, GlobalOpts};
use actions::ActionId;
use actions::TuiAction;
use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use engine::{EngineCmd, EngineEvent, spawn_engine};
use estado_core::domain::{ApprovalVerdict, EntityKind, QuestionState, TaskStatus};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use state::{
    ActiveView, BoardInspectorTab, BoardRow, ClickTarget, ComposerKind, ENTITY_THREADS_VIRTUAL_ID,
    FocusZone, InboxTierTab, InlineReplyTarget, JumpTarget, OverlayState, PendingSend, SendOrigin,
    TuiApp,
};
use std::io::{self, IsTerminal};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;
use text_input::{Edit, TextInput};

const UI_TICK_MS: u64 = 60;

/// Set while the TUI owns the terminal, so the guard and the panic hook restore it exactly once.
static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Owns raw mode, the alternate screen, mouse capture and bracketed paste for the TUI's
/// lifetime. Dropping it (normal quit or an error return) restores the terminal; a panic on the
/// UI thread restores it from the panic hook before the message prints.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> CliResult<Self> {
        enable_raw_mode().map_err(|e| CliError::msg(format!("enable raw mode: {e}")))?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        if let Err(e) = write_enter_sequence(&mut io::stdout()) {
            restore_terminal();
            return Err(CliError::msg(format!("enter alternate screen: {e}")));
        }
        install_panic_hook();
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Hand the terminal to the TUI. Bracketed paste makes a paste one `Event::Paste` instead of
/// keystrokes, so pasted newlines can never press Enter (#158). It is best effort: a terminal
/// without it (legacy Windows console) still starts, with pastes arriving as keys.
fn write_enter_sequence(out: &mut impl io::Write) -> io::Result<()> {
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
    let _ = execute!(out, EnableBracketedPaste);
    Ok(())
}

/// Give the terminal back: the reverse of [`write_enter_sequence`], cursor shown. Bracketed
/// paste goes first and on its own, so a terminal rejecting it can't skip the rest.
fn write_restore_sequence(out: &mut impl io::Write) -> io::Result<()> {
    let _ = execute!(out, DisableBracketedPaste);
    execute!(out, DisableMouseCapture, LeaveAlternateScreen, Show)
}

/// Turn mouse reporting on or off (`M`, #161). Off, the terminal's own text selection works.
fn write_mouse_capture(out: &mut impl io::Write, on: bool) -> io::Result<()> {
    if on {
        execute!(out, EnableMouseCapture)
    } else {
        execute!(out, DisableMouseCapture)
    }
}

/// OSC 52 "set clipboard" escape for `text` (#161): the terminal copies it, even over SSH.
fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))
}

/// Write [`osc52`] for `text` through the terminal backend and flush it out.
fn write_clipboard(out: &mut impl io::Write, text: &str) -> io::Result<()> {
    out.write_all(osc52(text).as_bytes())?;
    out.flush()
}

/// Standard padded base64, enough for OSC 52 without another dependency.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let n = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Hand the terminal to a child program (the Ctrl+G editor) and take it back (#162): leave
/// bracketed paste, mouse capture and the alternate screen, turn raw mode off (`raw(false)`),
/// run `f`, then restore all of it, mouse capture only if it was on (`M`).
fn suspended<W: io::Write, T>(
    out: &mut W,
    mouse_on: bool,
    raw: &mut dyn FnMut(bool),
    f: impl FnOnce() -> T,
) -> T {
    let _ = write_restore_sequence(out);
    raw(false);
    let result = f();
    raw(true);
    let _ = write_enter_sequence(out);
    if !mouse_on {
        let _ = write_mouse_capture(out, false);
    }
    result
}

/// Run `$VISUAL` / `$EDITOR` on the field `target` names, with the TUI suspended, and load the
/// result back into it unsent (#162).
fn run_editor_request(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut TuiApp,
    target: &state::EditorTarget,
) {
    let Some(text) = editor_text(app, target) else {
        return;
    };
    let command = editor::editor_command();
    let mut raw = |on: bool| {
        let _ = if on {
            enable_raw_mode()
        } else {
            disable_raw_mode()
        };
        TERMINAL_ACTIVE.store(on, Ordering::SeqCst);
    };
    let result = suspended(terminal.backend_mut(), app.mouse_capture, &mut raw, || {
        editor::edit_text(&command, &text)
    });
    // The editor drew over the screen: repaint everything.
    let _ = terminal.clear();
    match result {
        Ok(edited) => {
            apply_editor_text(app, target, edited);
            app.set_status("Loaded from the editor: review it, then send.");
        }
        Err(e) => app.last_error = Some(format!("Editor `{command}` failed: {e}")),
    }
}

/// Undo everything [`TerminalGuard::enter`] set up. Runs once, whichever exit path comes first.
fn restore_terminal() {
    if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = write_restore_sequence(&mut io::stdout());
        let _ = disable_raw_mode();
    }
}

/// Restore the terminal before a UI-thread panic prints, so the message lands on the normal
/// screen in cooked mode instead of vanishing with the alternate screen.
fn install_panic_hook() {
    let ui_thread = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == ui_thread {
            restore_terminal();
        }
        previous(info);
    }));
}

/// Launch the interactive Mission Control TUI from any directory. `theme` (`--theme`) wins over
/// the preset saved in `~/.estado/v2/tui.json` and is saved too (#165).
pub fn run_tui(
    opts: &GlobalOpts,
    refresh_secs: u64,
    show_all: bool,
    theme: Option<theme::Preset>,
) -> CliResult<()> {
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
    let settings_path = settings::TuiSettings::default_path();
    let mut tui_settings = settings_path
        .as_deref()
        .map(settings::TuiSettings::load)
        .unwrap_or_default();
    app.theme = settings::launch_theme(theme, &tui_settings);
    // `--theme` is remembered like a `T` press; otherwise nothing is written until one.
    let mut saved_theme = theme.is_none().then_some(app.theme);
    // Mouse capture as the terminal has it; `M` flips `app.mouse_capture` (#161).
    let mut mouse_captured = true;

    while !app.should_quit {
        if app.mouse_capture != mouse_captured {
            mouse_captured = app.mouse_capture;
            if let Err(e) = write_mouse_capture(terminal.backend_mut(), mouse_captured) {
                app.last_error = Some(format!("Could not switch mouse capture: {e}"));
            }
        }
        if let Some(text) = app.clipboard.take()
            && let Err(e) = write_clipboard(terminal.backend_mut(), &text)
        {
            app.last_error = Some(format!("Could not copy: {e}"));
        }

        if saved_theme != Some(app.theme) {
            saved_theme = Some(app.theme);
            if let Some(path) = settings_path.as_deref() {
                tui_settings.set_theme(app.theme);
                if let Err(e) = tui_settings.save(path) {
                    app.last_error = Some(format!("Could not save {}: {e}", path.display()));
                }
            }
        }

        while let Ok(ev) = engine.event_rx.try_recv() {
            apply_engine_event(&mut app, ev, &engine.cmd_tx);
        }

        terminal
            .draw(|frame| draw_frame(frame, &mut app))
            .map_err(|e| CliError::msg(e.to_string()))?;

        if let Some(target) = app.editor_request.take() {
            run_editor_request(&mut terminal, &mut app, &target);
            continue;
        }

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
                Event::Paste(text) => handle_paste(&mut app, &text, &engine.cmd_tx),
                Event::Resize(width, height) => app.set_viewport(width, height),
                _ => {}
            }
        }
    }

    let _ = engine.cmd_tx.send(EngineCmd::Stop);
    Ok(())
}

/// Draw one frame: the active view, any overlay on top, then the terminal cursor at the focused
/// text input's caret. With no input focused no cursor is set, so ratatui hides it (#158).
pub(crate) fn draw_frame(frame: &mut ratatui::Frame<'_>, app: &mut TuiApp) {
    theme::set_preset(app.theme);
    app.click_regions.clear();
    app.text_cursor = None;
    views::render(frame, app);
    overlays::render_overlays(frame, app);
    theme::recolor(frame.buffer_mut());
    if let Some((x, y)) = app.text_cursor {
        frame.set_cursor_position((x, y));
    }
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
            if matches!(
                app.active_view,
                ActiveView::Inbox | ActiveView::Decisions | ActiveView::Artifacts
            ) || (app.active_view == ActiveView::Board
                && app.board_inspector_tab == BoardInspectorTab::Chat)
            {
                mark_thread_read(app, &thread_id, cmd_tx);
            }
        }
        EngineEvent::PickHistoryLoaded {
            question_id,
            entries,
        } => {
            if let Some(h) = app
                .pick_history
                .as_mut()
                .filter(|h| h.question_id == question_id)
            {
                h.entries = Some(entries);
            }
        }
        EngineEvent::SearchResults { query, hits } => {
            if let OverlayState::QuickJump {
                query: ref cur_q,
                ref mut loading,
                ..
            } = app.overlay
                && cur_q.as_str().trim() == query.trim()
            {
                *loading = false;
                app.last_search_hits = hits;
                app.rebuild_quick_jump_results();
            }
        }
        EngineEvent::ActionSucceeded { message, action_id } => {
            app.set_status(message);
            send_succeeded(app, action_id);
        }
        EngineEvent::Created(created) => {
            app.pending_select = Some(created);
        }
        EngineEvent::ActionFailed { message, action_id } => {
            app.pending_question_ids.clear();
            send_failed(app, action_id, &message);
            app.last_error = Some(message);
        }
        EngineEvent::HumanStepUpStarted {
            action_hint,
            user_code,
            verification_uri,
            action_id,
        } => {
            step_up_started(app, action_id);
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
            step_up_completed(app);
        }
        EngineEvent::HumanStepUpFailed { error, action_id } => {
            // Nothing was answered: let the question be answered again (#163), and hand a send
            // waiting on this approval its text back with the error (#158).
            app.pending_question_ids.clear();
            let message = format!("Approval failed: {error}");
            if fail_step_up_sends(app, action_id, &message) {
                app.last_error = Some(message);
            } else if let OverlayState::HumanStepUp {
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
                let version = q.version;
                let key = format!("question:{qid}");
                if app.active_entity_key.as_deref() != Some(key.as_str()) {
                    let _ = cmd_tx.send(EngineCmd::LoadEntityChat {
                        entity_kind: EntityKind::Question,
                        entity_id: qid.clone(),
                    });
                } else if let Some(eth) = app.active_entity_thread_id.clone() {
                    mark_thread_read(app, &eth, cmd_tx);
                }
                request_pick_history(app, qid, version, cmd_tx);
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
        ActiveView::Artifacts => {
            if let Some(a) = app.selected_artifact() {
                let aid = a.artifact.id.0.clone();
                let key = format!("artifact:{aid}");
                if app.active_entity_key.as_deref() != Some(key.as_str()) {
                    let _ = cmd_tx.send(EngineCmd::LoadEntityChat {
                        entity_kind: EntityKind::Artifact,
                        entity_id: aid,
                    });
                } else if let Some(eth) = app.active_entity_thread_id.clone() {
                    mark_thread_read(app, &eth, cmd_tx);
                }
            }
        }
        _ => {}
    }
}

/// Load the selected question's pick history once per question version; a newer pick bumps the
/// version and reloads it, keeping the old list on screen meanwhile (#162).
fn request_pick_history(
    app: &mut TuiApp,
    question_id: String,
    version: i64,
    cmd_tx: &Sender<EngineCmd>,
) {
    let current = app.pick_history.as_ref();
    if current.is_some_and(|h| h.question_id == question_id && h.version == version) {
        return;
    }
    let entries = current
        .filter(|h| h.question_id == question_id)
        .and_then(|h| h.entries.clone());
    app.pick_history = Some(state::PickHistory {
        question_id: question_id.clone(),
        version,
        entries,
    });
    let _ = cmd_tx.send(EngineCmd::LoadPickHistory { question_id });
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

    // A scrolled-up chat showing "↓ N newer": G jumps down to them from any pane (#161).
    if key.code == KeyCode::Char('G') && app.chat_newer > 0 && inspector_bottom_anchored(app) {
        app.inspector_scroll = 0;
        app.chat_newer = 0;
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
        KeyCode::Char('?') => open_help(app),
        KeyCode::Char('/') => {
            open_quick_jump(app);
        }
        KeyCode::Char('b') => toggle_sidebar(app),
        KeyCode::Char('M') => toggle_mouse_capture(app),
        KeyCode::Char('Y') => copy_selection(app),
        // Cycle colour presets (#165); `run_tui` saves the choice.
        KeyCode::Char('T') => {
            app.theme = app.theme.next();
            app.set_status(format!("Theme: {} (T for next)", app.theme.name()));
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
            app.toggle_show_all();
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
            } else if app.active_view == ActiveView::Inbox
                && app.focus == FocusZone::MainSecondary
                && app.inbox_tier != InboxTierTab::Blocking
            {
                // Enter on an inbox item's details opens its thread (#162).
                open_inbox_item_thread(app, cmd_tx);
            } else {
                request_active_lazy_details(app, cmd_tx);
            }
        }
        // Approvals: gates to sign off and agents waiting on a permission prompt (#162).
        KeyCode::Char('V') => open_approvals(app),
        // Interactive actions (#140, #149)
        KeyCode::Char('c') if app.active_view != ActiveView::Party => {
            focus_inline_reply_composer(app);
        }
        // Rooms: n starts a thread in the selected room, N creates a room (#164).
        KeyCode::Char('n') if app.active_view == ActiveView::Rooms => {
            open_new_thread_composer(app);
        }
        KeyCode::Char('N') if app.active_view == ActiveView::Rooms => {
            app.overlay = OverlayState::composer(ComposerKind::NewRoom, 0, room_slug_hint(""));
        }
        // Rooms: X archives the room (Rooms column) or deletes the thread, m mutes (#162).
        KeyCode::Char('X') if app.active_view == ActiveView::Rooms => confirm_archive(app),
        KeyCode::Char('m') if app.active_view == ActiveView::Rooms => toggle_mute(app, cmd_tx),
        // Needs You: o opens the item's thread, C acks a category, R retires (#162).
        KeyCode::Char('o') if app.active_view == ActiveView::Inbox => {
            open_inbox_item_thread(app, cmd_tx);
        }
        KeyCode::Char('C') if app.active_view == ActiveView::Inbox => confirm_ack_all(app),
        KeyCode::Char('R') if app.active_view == ActiveView::Inbox => open_retire_composer(app),
        // Board: N subtask, e edit, X cancel, D delete, f filter, o sort (#162).
        KeyCode::Char('N') if app.active_view == ActiveView::Board => open_subtask_composer(app),
        KeyCode::Char('e') if app.active_view == ActiveView::Board => open_edit_composer(app),
        KeyCode::Char('X') if app.active_view == ActiveView::Board => open_cancel_composer(app),
        KeyCode::Char('D') if app.active_view == ActiveView::Board => confirm_delete_task(app),
        KeyCode::Char('f') if app.active_view == ActiveView::Board => {
            let raw = app
                .board_filter
                .as_ref()
                .map(|f| f.raw.clone())
                .unwrap_or_default();
            app.overlay = OverlayState::composer_with(
                ComposerKind::BoardFilter,
                0,
                "Status, @assignee, p0..p3 or words; Enter applies, empty clears.",
                &raw,
                "",
            );
        }
        KeyCode::Char('o') if app.active_view == ActiveView::Board => {
            app.change_lists(|a| a.board_sort = a.board_sort.next());
            request_active_lazy_details(app, cmd_tx);
            let label = app.board_sort.label();
            app.set_status(format!("Board sorted by {label} (o for next)"));
        }
        // Decisions: n records one, s supersedes the selected one (#162).
        KeyCode::Char('n') if app.active_view == ActiveView::Decisions => {
            app.overlay = OverlayState::composer(
                ComposerKind::NewDecision { supersedes: None },
                0,
                "Recorded as accepted. ↓ moves to the body.",
            );
        }
        KeyCode::Char('s') if app.active_view == ActiveView::Decisions => {
            open_supersede_composer(app);
        }
        // Artifacts: f filters kind, y approves, R requests changes (#155).
        KeyCode::Char('f') if app.active_view == ActiveView::Artifacts => {
            app.change_lists(|a| a.artifact_kind_filter = a.artifact_kind_filter.next());
            request_active_lazy_details(app, cmd_tx);
            let label = app.artifact_kind_filter.label();
            app.set_status(format!("Artifacts filter: {label} (f for next)"));
        }
        KeyCode::Char('y') if app.active_view == ActiveView::Artifacts => {
            confirm_artifact_verdict(app, estado_core::domain::ApprovalVerdict::Approved);
        }
        KeyCode::Char('R') if app.active_view == ActiveView::Artifacts => {
            confirm_artifact_verdict(app, estado_core::domain::ApprovalVerdict::ChangesRequested);
        }
        // Party: o opens the agent's task, c messages it there, X removes it (#162).
        KeyCode::Char('o') if app.active_view == ActiveView::Party => open_agent_task(app, cmd_tx),
        KeyCode::Char('c') if app.active_view == ActiveView::Party => message_agent(app),
        KeyCode::Char('X') if app.active_view == ActiveView::Party => confirm_remove_agent(app),
        KeyCode::Char('n') => {
            app.overlay = OverlayState::composer(
                ComposerKind::NewTask,
                2,
                "Priority: P2 (press Tab to cycle P0..P3)",
            );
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
        // Done is final for the Board: ask first (#162).
        KeyCode::Char('d') if app.active_view == ActiveView::Board => confirm_complete_task(app),
        KeyCode::Char('x') if app.active_view == ActiveView::Board => {
            if let Some(t) = app.selected_task() {
                app.overlay = OverlayState::composer(
                    ComposerKind::StallTask {
                        task_id: t.id.0.clone(),
                        code: t.code.clone(),
                    },
                    1,
                    format!("Stalling task #{}", t.code),
                );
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
                app.overlay = OverlayState::composer(
                    ComposerKind::PauseProject,
                    0,
                    "Emergency Brake: pauses dispatches, patrols & runners",
                );
            }
        }
        _ => {}
    }
}

/// `b`: show or hide the sidebar. The choice holds until a resize crosses the auto-collapse
/// width (#161); a terminal too narrow to fit it says so instead of silently doing nothing.
fn toggle_sidebar(app: &mut TuiApp) {
    app.sidebar_open = !app.sidebar_open;
    app.ensure_focus_visible();
    if app.sidebar_open && !app.sidebar_visible() {
        app.set_status(format!(
            "Too narrow for the sidebar: it needs {} columns.",
            state::SIDEBAR_MIN_TOTAL_WIDTH
        ));
    }
}

/// `M`: hand the mouse to the terminal (so its own text selection works) or take it back (#161).
fn toggle_mouse_capture(app: &mut TuiApp) {
    app.mouse_capture = !app.mouse_capture;
    app.set_status(if app.mouse_capture {
        "Mouse capture on: clicks and the wheel drive the TUI (M to release)."
    } else {
        "Mouse capture off: drag to select text; M takes the mouse back."
    });
}

/// `Y`: copy what is selected to the system clipboard with OSC 52 (#161).
fn copy_selection(app: &mut TuiApp) {
    match selection_text(app).filter(|t| !t.trim().is_empty()) {
        Some(text) => {
            let preview: String = state::collapse_whitespace(&text).chars().take(48).collect();
            let more = if text.chars().count() > 48 { "…" } else { "" };
            app.set_status(format!("Copied: {preview}{more}"));
            app.clipboard = Some(text);
        }
        None => app.set_status("Nothing to copy here: select a task, question or message."),
    }
}

/// What `Y` copies: the task's code and title, the question, the message at the bottom of an
/// open chat, or the selected decision / event / agent / project.
fn selection_text(app: &TuiApp) -> Option<String> {
    if app.focus == FocusZone::SidebarProjects {
        return app
            .projects
            .get(app.sidebar_project_idx)
            .map(|p| p.project.name.clone());
    }
    let chat_message = |messages: &[estado_core::domain::Message]| {
        let idx = app
            .chat_bottom_msg
            .unwrap_or(messages.len().saturating_sub(1));
        messages
            .get(idx)
            .filter(|m| m.deleted_at_ms.is_none())
            .map(|m| m.body.clone())
    };
    match app.active_view {
        ActiveView::Overview => None,
        ActiveView::Board => {
            let task = app.selected_task()?;
            let chat_key = format!("task:{}", task.id.0);
            if app.board_inspector_tab == BoardInspectorTab::Chat
                && app.focus == FocusZone::MainSecondary
                && app.active_entity_key.as_deref() == Some(chat_key.as_str())
                && let Some(body) = chat_message(&app.active_entity_messages)
            {
                return Some(body);
            }
            Some(format!("#{} {}", task.code, task.title))
        }
        ActiveView::Inbox if app.inbox_tier == InboxTierTab::Blocking => {
            let q = app.selected_question()?;
            let mut text = format!("Q{} {}", q.num, q.title);
            if !q.body.trim().is_empty() {
                text.push_str("\n\n");
                text.push_str(q.body.trim());
            }
            Some(text)
        }
        ActiveView::Inbox => {
            let items = app.inbox_items_for_active_tier();
            let item = items.get(app.inbox_state.selected()?)?;
            ["body", "summary", "title", "thread_title"]
                .iter()
                .find_map(|k| item.payload.get(*k).and_then(|v| v.as_str()))
                .map(str::to_string)
                .or_else(|| Some(item.kind.clone()))
        }
        ActiveView::Rooms => {
            let thread = app.selected_thread()?;
            if app.active_thread_id.as_deref() == Some(thread.id.0.as_str())
                && let Some(body) = chat_message(&app.active_thread_messages)
            {
                return Some(body);
            }
            Some(thread.title.clone())
        }
        ActiveView::Decisions => app
            .selected_decision()
            .map(|d| format!("D{} {}", d.num, d.title)),
        ActiveView::Artifacts => app
            .selected_artifact()
            .map(|a| format!("{} {}", a.code(), a.artifact.title)),
        ActiveView::Timeline => {
            let snap = app.snapshot.as_ref()?;
            let ev = snap.events.get(app.timeline_state.selected()?)?;
            Some(state::format_event_summary(ev))
        }
        ActiveView::Party => {
            let snap = app.snapshot.as_ref()?;
            let agent = snap.agents.get(app.party_state.selected()?)?;
            Some(format!("@{}", agent.agent.handle))
        }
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
    app.overlay = OverlayState::composer(
        ComposerKind::NewThread {
            room_id,
            room_label,
        },
        0,
        hint,
    );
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
    app.overlay = OverlayState::composer(
        ComposerKind::AnswerQuestion {
            question_id: q.id.0.clone(),
            code,
            title: q.title.clone(),
        },
        1,
        hint,
    );
}

// ---------------------------------------------------------------------------
// Web parity actions (#162): every irreversible one goes through a confirm prompt
// ---------------------------------------------------------------------------

/// `d` on Board: confirm, then mark the selected task done.
fn confirm_complete_task(app: &mut TuiApp) {
    let Some(t) = app.selected_task() else {
        return;
    };
    if t.status.is_terminal() {
        let msg = format!("#{} is already {}.", t.code, t.status.as_str());
        app.set_status(msg);
        return;
    }
    app.overlay = OverlayState::confirm(
        format!(" Mark #{} done? ", t.code),
        vec![
            t.title.clone(),
            "Closes the task; agents stop working on it.".into(),
        ],
        "mark done",
        TuiAction::CompleteTask {
            task_id: t.id.0.clone(),
            msg: None,
        },
        None,
    );
}

/// `X` on Board: ask why, then confirm the cancel.
fn open_cancel_composer(app: &mut TuiApp) {
    let Some(t) = app.selected_task() else {
        return;
    };
    if t.status.is_terminal() {
        let msg = format!("#{} is already {}.", t.code, t.status.as_str());
        app.set_status(msg);
        return;
    }
    let (task_id, code) = (t.id.0.clone(), t.code.clone());
    let hint = format!("Cancelling #{code}: {}", t.title);
    app.overlay = OverlayState::composer(ComposerKind::CancelTask { task_id, code }, 0, hint);
}

/// `D` on Board: confirm, then soft-delete the selected task.
fn confirm_delete_task(app: &mut TuiApp) {
    let Some(t) = app.selected_task() else {
        return;
    };
    app.overlay = OverlayState::confirm(
        format!(" Delete #{}? ", t.code),
        vec![
            t.title.clone(),
            "The task is deleted and leaves the Board.".into(),
        ],
        "delete",
        TuiAction::DeleteTask {
            task_id: t.id.0.clone(),
            code: t.code.clone(),
        },
        None,
    );
}

/// `e` on Board: edit the selected task's title, body and priority.
fn open_edit_composer(app: &mut TuiApp) {
    let Some(t) = app.selected_task() else {
        return;
    };
    let kind = ComposerKind::EditTask {
        task_id: t.id.0.clone(),
        code: t.code.clone(),
        priority: t.priority,
    };
    app.overlay = OverlayState::composer_with(
        kind,
        t.priority,
        "↓ edits the body · Tab cycles P0..P3",
        &t.title.clone(),
        &t.description.clone(),
    );
}

/// `N` on Board: a subtask of the selected task.
fn open_subtask_composer(app: &mut TuiApp) {
    let Some(t) = app.selected_task() else {
        app.set_status("Select a task to add a subtask to.");
        return;
    };
    if t.parent_task_id.is_some() {
        let msg = format!("#{} is a subtask: add subtasks to its parent.", t.code);
        app.set_status(msg);
        return;
    }
    let kind = ComposerKind::NewSubtask {
        parent_id: t.id.0.clone(),
        parent_code: t.code.clone(),
    };
    app.overlay = OverlayState::composer(kind, t.priority, task_form_hint(t.priority));
}

fn task_form_hint(priority: u8) -> String {
    format!("Priority: P{priority} (Tab cycles P0..P3) · ↓ adds a body")
}

/// `X` in Rooms: archive the selected room (Rooms column) or delete the selected thread.
fn confirm_archive(app: &mut TuiApp) {
    if app.focus == FocusZone::RoomsList {
        let entries = app.room_entries();
        let Some((room_id, label, _)) = entries
            .get(app.room_idx.min(entries.len().saturating_sub(1)))
            .cloned()
        else {
            return;
        };
        let slug = label.trim_start_matches('#').to_string();
        if room_id == ENTITY_THREADS_VIRTUAL_ID {
            app.set_status("Tasks & Items isn't a room: it lists task and question discussions.");
            return;
        }
        // Like the web, #general always stays.
        if slug == "general" {
            app.set_status("#general can't be archived.");
            return;
        }
        app.overlay = OverlayState::confirm(
            format!(" Archive room #{slug}? "),
            vec!["Its threads leave the Rooms list.".into()],
            "archive",
            TuiAction::ArchiveRoom { room_id, slug },
            None,
        );
        return;
    }
    if in_virtual_room(app) {
        app.set_status(
            "Task and question discussions belong to their item: they can't be deleted here.",
        );
        return;
    }
    let Some(th) = app.selected_thread() else {
        return;
    };
    let title = if th.title.trim().is_empty() {
        "Thread".to_string()
    } else {
        th.title.clone()
    };
    app.overlay = OverlayState::confirm(
        format!(" Delete thread \"{title}\"? "),
        vec!["The thread and all its messages are deleted.".into()],
        "delete",
        TuiAction::DeleteThread {
            thread_id: th.id.0.clone(),
            title,
        },
        None,
    );
}

/// `m` in Rooms: mute or unmute this TUI's subscription to the open thread, as the web's
/// toggle does (subscribed → muted, otherwise → subscribed).
fn toggle_mute(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    let Some(subscribed) = app.subscribed_to_open_thread() else {
        app.set_status("Open a thread first (Enter), then m mutes or unmutes it.");
        return;
    };
    let Some(thread_id) = app.selected_thread().map(|t| t.id.0.clone()) else {
        return;
    };
    app.set_status(if subscribed {
        "Muting…"
    } else {
        "Unmuting…"
    });
    let _ = cmd_tx.send(EngineCmd::ExecuteAction(TuiAction::SetThreadSubscription {
        thread_id,
        muted: subscribed,
    }));
}

/// `o` / Enter on a Mentions or Ready & FYI item: open its thread in Rooms (#159 jump path).
fn open_inbox_item_thread(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    if app.inbox_tier == InboxTierTab::Blocking {
        app.set_status("o opens an item's thread: Tab to Mentions or Ready & FYI.");
        return;
    }
    let thread_id = app.inbox_state.selected().and_then(|idx| {
        app.inbox_items_for_active_tier()
            .get(idx)
            .and_then(|item| item.thread_id.as_ref().map(|t| t.0.clone()))
    });
    match thread_id {
        Some(tid) => apply_jump_target(app, JumpTarget::Thread(tid), cmd_tx),
        None => app.set_status("This item isn't in a thread."),
    }
}

/// `C` in Needs You: acknowledge every item of the open category, after a confirm. Each item
/// is acked on its own, like the web: a tier-wide ack would also clear mentions in that tier.
fn confirm_ack_all(app: &mut TuiApp) {
    if app.inbox_tier == InboxTierTab::Blocking {
        app.set_status("Ack All covers Mentions, Ready & FYI and Background: Tab to one.");
        return;
    }
    let label = app.inbox_tier.label().to_string();
    let item_ids: Vec<String> = app
        .inbox_items_for_active_tier()
        .iter()
        .map(|i| i.id.clone())
        .collect();
    if item_ids.is_empty() {
        app.set_status(format!("Nothing to acknowledge in {label}."));
        return;
    }
    let n = item_ids.len();
    app.overlay = OverlayState::confirm(
        format!(" Acknowledge all {label}? "),
        vec![format!(
            "{n} item(s) leave Needs You. This can't be undone."
        )],
        "ack all",
        TuiAction::AckInboxItems { item_ids, label },
        None,
    );
}

/// `R` in Needs You: retire the selected open question with a reason (a confirm follows).
fn open_retire_composer(app: &mut TuiApp) {
    let Some(q) = app.selected_question() else {
        app.set_status("R retires questions: Tab to Blocking and select an open question.");
        return;
    };
    let code = format!("Q{}", q.num);
    if q.state != QuestionState::Open {
        let msg = format!("{code} is {}: nothing to retire.", q.state.as_str());
        app.set_status(msg);
        return;
    }
    let kind = ComposerKind::RetireQuestion {
        question_id: q.id.0.clone(),
        code,
        title: q.title.clone(),
    };
    app.overlay = OverlayState::composer(kind, 0, "Retiring closes it without an answer.");
}

/// `V`: the approvals list.
fn open_approvals(app: &mut TuiApp) {
    if app.approval_rows().is_empty() {
        app.set_status("No approvals pending: no sign-off gates, no agent waiting on a prompt.");
        return;
    }
    app.overlay = OverlayState::Approvals { selected: 0 };
}

/// `s` in Decisions: record a decision that supersedes the selected one (confirm follows).
fn open_supersede_composer(app: &mut TuiApp) {
    let Some(d) = app.selected_decision() else {
        return;
    };
    let code = format!("D{}", d.num);
    if d.status == estado_core::domain::DecisionStatus::Superseded {
        app.set_status(format!("{code} is already superseded."));
        return;
    }
    let kind = ComposerKind::NewDecision {
        supersedes: Some((d.id.0.clone(), code.clone())),
    };
    app.overlay = OverlayState::composer_with(
        kind,
        0,
        format!("Edit {code} into its replacement; {code} becomes superseded."),
        &d.title.clone(),
        &d.body.clone(),
    );
}

fn selected_agent(app: &TuiApp) -> Option<&state::AgentRosterWire> {
    let snap = app.snapshot.as_ref()?;
    snap.agents.get(app.party_state.selected()?)
}

/// The selected agent's current task: `(id, code)`.
fn agent_task(app: &TuiApp) -> Option<(String, String)> {
    let agent = selected_agent(app)?;
    let task_id = agent
        .telemetry
        .as_ref()?
        .current_task_id
        .as_ref()?
        .0
        .clone();
    let code = app
        .snapshot
        .as_ref()?
        .tasks
        .iter()
        .find(|t| t.id.0 == task_id)
        .map_or_else(|| task_id.clone(), |t| t.code.clone());
    Some((task_id, code))
}

/// `o` in Party: open the selected agent's current task on the Board.
fn open_agent_task(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    match agent_task(app) {
        Some((task_id, _)) => apply_jump_target(app, JumpTarget::Task(task_id), cmd_tx),
        None => app.set_status("This agent isn't working on a task."),
    }
}

/// `c` in Party: message the selected agent on its current task's chat; the `@mention` wakes it.
fn message_agent(app: &mut TuiApp) {
    let Some(handle) = selected_agent(app).map(|a| a.agent.handle.clone()) else {
        return;
    };
    let Some((task_id, code)) = agent_task(app) else {
        app.set_status(format!(
            "@{handle} has no current task to talk on: mention it in a Rooms thread."
        ));
        return;
    };
    let kind = ComposerKind::EntityReply {
        entity_kind: EntityKind::Task,
        entity_id: task_id,
        label: format!("Task #{code} (to @{handle})"),
    };
    app.overlay = OverlayState::composer_with(
        kind,
        0,
        format!("Posts on #{code}'s chat, mentioning @{handle}."),
        &format!("@{handle} "),
        "",
    );
}

/// `X` in Party: remove the selected agent from the project (web "Remove"), after a confirm
/// and a human step-up.
fn confirm_remove_agent(app: &mut TuiApp) {
    let Some(agent) = selected_agent(app) else {
        return;
    };
    let handle = agent.agent.handle.clone();
    app.overlay = OverlayState::confirm(
        format!(" Remove @{handle}? "),
        vec![
            "The agent leaves this project and its task leases are released.".into(),
            "🔒 Needs a human session (approve once in the browser).".into(),
        ],
        "remove",
        TuiAction::RemoveAgent {
            principal_id: agent.agent.principal_id.0.clone(),
            handle,
        },
        None,
    );
}

fn confirm_artifact_verdict(app: &mut TuiApp, verdict: estado_core::domain::ApprovalVerdict) {
    let Some(wire) = app.selected_artifact() else {
        return;
    };
    let code = wire.code();
    let title = wire.artifact.title.clone();
    let artifact_id = wire.artifact.id.0.clone();
    let (heading, action_lbl, note) = match verdict {
        estado_core::domain::ApprovalVerdict::Approved => (
            format!(" Approve {code}? "),
            "approve",
            "Marks this artifact approved and notifies its author.",
        ),
        _ => (
            format!(" Request changes on {code}? "),
            "request changes",
            "Returns this artifact to draft and notifies its author.",
        ),
    };
    app.overlay = OverlayState::confirm(
        heading,
        vec![
            format!("{code}: {title}"),
            note.into(),
            "🔒 Needs a human session (approve once in the browser).".into(),
        ],
        action_lbl,
        TuiAction::ApproveArtifact {
            artifact_id,
            code,
            verdict,
            note: None,
        },
        None,
    );
}

/// The text Ctrl+G hands to the editor for `target` (#162): the reply draft, or the composer's
/// focused field. `None` once that field is gone or locked while sending.
fn editor_text(app: &TuiApp, target: &state::EditorTarget) -> Option<String> {
    match target {
        state::EditorTarget::Reply { draft_key } => (!app.reply_sending(draft_key))
            .then(|| app.inline_composer.draft(draft_key).to_string()),
        state::EditorTarget::Composer => match &app.overlay {
            OverlayState::Composer {
                input,
                form,
                pending: None,
                ..
            } => Some(match form {
                Some(f) if f.body_focused => f.body.as_str().to_string(),
                _ => input.as_str().to_string(),
            }),
            _ => None,
        },
    }
}

/// Put the editor's text back into `target`'s field, cursor at the end, never sending it
/// (#162). The editor's trailing newline is dropped; one-line fields get newlines as spaces.
fn apply_editor_text(app: &mut TuiApp, target: &state::EditorTarget, text: String) {
    let text = text_input::normalize_paste(&text);
    let text = text.trim_end_matches('\n');
    match target {
        state::EditorTarget::Reply { draft_key } => {
            if app.reply_sending(draft_key) {
                return;
            }
            *app.inline_composer.input_mut(draft_key) = TextInput::new(text);
            if text.contains('\n') {
                app.inline_composer.multiline = true;
            }
            clear_reply_error(app, draft_key);
            app.inline_composer.focus_for(draft_key);
        }
        state::EditorTarget::Composer => {
            if let OverlayState::Composer {
                kind,
                input,
                form,
                hint,
                pending: None,
                error,
                ..
            } = &mut app.overlay
            {
                match form {
                    Some(f) if f.body_focused => f.body = TextInput::new(text),
                    _ if kind.allows_newlines() => *input = TextInput::new(text),
                    _ => *input = TextInput::new(&text_input::flatten_newlines(text)),
                }
                *error = None;
                if *kind == ComposerKind::NewRoom {
                    *hint = room_slug_hint(input.as_str());
                }
            }
        }
    }
}

fn open_help(app: &mut TuiApp) {
    app.overlay = OverlayState::Help;
    app.overlay_scroll = 0;
}

fn open_quick_jump(app: &mut TuiApp) {
    app.last_search_hits.clear();
    app.overlay = OverlayState::QuickJump {
        query: TextInput::default(),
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

/// Send the reply box draft. The text stays (read-only, "Sending…") until the engine reports
/// back: success clears it, failure hands it back focused with the error (#158).
fn submit_inline_composer(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    let Some(target) = app.active_inline_reply_target() else {
        app.inline_composer.focused = false;
        return;
    };
    let key = target.key();
    if app.reply_sending(&key) {
        app.set_status(STILL_SENDING_NOTICE);
        return;
    }
    let body = app.inline_composer.draft(&key).trim().to_string();
    if body.is_empty() {
        return;
    }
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
    clear_reply_error(app, &key);
    track_send(app, &action, SendOrigin::Reply { draft_key: key });
    app.inline_composer.focused = false;
    let _ = cmd_tx.send(EngineCmd::ExecuteAction(action));
}

const STILL_SENDING_NOTICE: &str = "Sending… the text unlocks if the send fails.";

fn clear_reply_error(app: &mut TuiApp, draft_key: &str) {
    if app.inline_composer.error_for(draft_key).is_some() {
        app.inline_composer.error = None;
    }
}

/// Insert typed or pasted text into the reply draft; a newline switches to multiline. Refused
/// while that draft is being sent.
fn insert_reply_text(app: &mut TuiApp, draft_key: &str, text: &str) {
    if app.reply_sending(draft_key) {
        app.set_status(STILL_SENDING_NOTICE);
        return;
    }
    app.inline_composer.input_mut(draft_key).insert_str(text);
    if text.contains('\n') {
        app.inline_composer.multiline = true;
    }
    clear_reply_error(app, draft_key);
}

/// Editing keys for the reply draft (#158). While it's being sent only cursor moves apply.
fn edit_reply(app: &mut TuiApp, draft_key: &str, key: &KeyEvent) {
    let multiline = app.inline_composer.multiline;
    if app.reply_sending(draft_key) {
        let mut probe = app
            .inline_composer
            .input(draft_key)
            .cloned()
            .unwrap_or_default();
        match probe.handle_key(key, multiline) {
            Edit::Moved => *app.inline_composer.input_mut(draft_key) = probe,
            Edit::Edited => app.set_status(STILL_SENDING_NOTICE),
            Edit::Unhandled => {}
        }
        return;
    }
    if app
        .inline_composer
        .input_mut(draft_key)
        .handle_key(key, multiline)
        == Edit::Edited
    {
        clear_reply_error(app, draft_key);
    }
}

/// Docked reply box keys (#149, #158). One-line: Enter sends, Alt+Enter / Ctrl+J add a line.
/// Multiline (Ctrl+O toggles): Enter adds a line, Ctrl+S sends. Readline editing everywhere,
/// so Ctrl+E is end-of-line and Ctrl+K deletes to the line end here.
fn handle_inline_composer_key(app: &mut TuiApp, key: KeyEvent, cmd_tx: &Sender<EngineCmd>) {
    let Some(target) = app.active_inline_reply_target() else {
        app.inline_composer.focused = false;
        return;
    };
    let tkey = target.key();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let multiline = app.inline_composer.multiline;

    // The `@mention` list owns ↑/↓, Tab, Enter and Esc while it is open (#161).
    if let Some(popup) = app.mention_popup() {
        let n = popup.candidates.len();
        let plain = !ctrl && !alt && !shift;
        match key.code {
            KeyCode::Down if plain => {
                app.inline_composer.mention_selected = (popup.selected + 1) % n;
                return;
            }
            KeyCode::Up if plain => {
                app.inline_composer.mention_selected = (popup.selected + n - 1) % n;
                return;
            }
            KeyCode::Tab | KeyCode::Enter if plain => {
                complete_mention(app, &tkey, &popup, popup.selected);
                return;
            }
            KeyCode::Esc => {
                app.inline_composer.mention_dismissed = Some(popup.start);
                return;
            }
            _ => {}
        }
    }
    let mention_before = app
        .inline_composer
        .input(&tkey)
        .and_then(text_input::TextInput::mention_at_cursor);

    match key.code {
        KeyCode::Esc => {
            app.inline_composer.focused = false;
        }
        // Scroll the thread messages above while continuing to type.
        KeyCode::PageDown => scroll_inspector(app, 5),
        KeyCode::PageUp => scroll_inspector(app, -5),
        KeyCode::Char('o') if ctrl => {
            app.inline_composer.multiline = !multiline;
        }
        // Edit the draft in $VISUAL / $EDITOR; it comes back unsent (#162).
        KeyCode::Char('g') if ctrl => {
            if app.reply_sending(&tkey) {
                app.set_status(STILL_SENDING_NOTICE);
            } else {
                app.editor_request = Some(state::EditorTarget::Reply {
                    draft_key: tkey.clone(),
                });
            }
        }
        KeyCode::Char('s') if ctrl => submit_inline_composer(app, cmd_tx),
        KeyCode::Enter if ctrl => submit_inline_composer(app, cmd_tx),
        KeyCode::Char('j') if ctrl => insert_reply_text(app, &tkey, "\n"),
        KeyCode::Enter if alt || shift || multiline => insert_reply_text(app, &tkey, "\n"),
        KeyCode::Enter => submit_inline_composer(app, cmd_tx),
        // One-line reply: ↑/↓ scroll the chat above, like a chat app (#159).
        KeyCode::Up if !multiline => scroll_inspector(app, -1),
        KeyCode::Down if !multiline => scroll_inspector(app, 1),
        KeyCode::Tab => insert_reply_text(app, &tkey, "  "),
        _ => edit_reply(app, &tkey, &key),
    }
    sync_mention(app, &tkey, mention_before);
}

/// After a reply-box key: a changed `@query` starts at the top match again, and once the cursor
/// leaves a mention Esc's dismissal of its list is forgotten (#161).
fn sync_mention(app: &mut TuiApp, draft_key: &str, before: Option<(usize, usize, String)>) {
    let after = app
        .inline_composer
        .input(draft_key)
        .and_then(text_input::TextInput::mention_at_cursor);
    if after != before {
        app.inline_composer.mention_selected = 0;
    }
    if after.map(|(start, _, _)| start) != app.inline_composer.mention_dismissed {
        app.inline_composer.mention_dismissed = None;
    }
}

/// Replace the `@query` being typed with `@handle ` (#161).
fn complete_mention(app: &mut TuiApp, draft_key: &str, popup: &state::MentionPopup, idx: usize) {
    let Some(handle) = popup.candidates.get(idx) else {
        return;
    };
    app.inline_composer.input_mut(draft_key).replace_range(
        popup.start,
        popup.end,
        &format!("@{handle} "),
    );
    app.inline_composer.mention_selected = 0;
    clear_reply_error(app, draft_key);
}

/// Bracketed paste (#158): the text goes in at the cursor of the focused input and never sends.
/// The reply box and multi-line composers keep newlines (the reply box switches to multiline);
/// Quick Jump, titles, names and reasons get them as spaces.
pub fn handle_paste(app: &mut TuiApp, text: &str, cmd_tx: &Sender<EngineCmd>) {
    let text = text_input::normalize_paste(text);
    if text.is_empty() {
        return;
    }
    match &mut app.overlay {
        OverlayState::QuickJump { query, .. } => {
            query.insert_str(&text_input::flatten_newlines(&text));
            quick_jump_query_changed(app, cmd_tx);
        }
        OverlayState::Composer {
            form: Some(form),
            pending: None,
            error,
            ..
        } if form.body_focused => {
            form.body.insert_str(&text);
            *error = None;
        }
        OverlayState::Composer {
            kind,
            input,
            hint,
            pending: None,
            error,
            ..
        } => {
            if kind.allows_newlines() {
                input.insert_str(&text);
            } else {
                input.insert_str(&text_input::flatten_newlines(&text));
            }
            *error = None;
            if *kind == ComposerKind::NewRoom {
                *hint = room_slug_hint(input.as_str());
            }
        }
        OverlayState::None if app.inline_composer.focused => {
            if let Some(target) = app.active_inline_reply_target() {
                insert_reply_text(app, &target.key(), &text);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Safe draft send (#158): a submitted draft stays until the engine reports on it
// ---------------------------------------------------------------------------

/// Remember a send so its result (matched by [`TuiAction::id`]) can clear or restore its text.
fn track_send(app: &mut TuiApp, action: &TuiAction, origin: SendOrigin) -> ActionId {
    let action_id = action.id();
    app.pending_sends.push(PendingSend {
        action_id,
        origin,
        awaiting_step_up: false,
    });
    action_id
}

fn take_send(app: &mut TuiApp, action_id: ActionId) -> Option<PendingSend> {
    let idx = app
        .pending_sends
        .iter()
        .position(|p| p.action_id == action_id)?;
    Some(app.pending_sends.remove(idx))
}

/// The engine confirmed a send: drop its draft / close its composer.
fn send_succeeded(app: &mut TuiApp, action_id: ActionId) {
    let Some(sent) = take_send(app, action_id) else {
        return;
    };
    match sent.origin {
        SendOrigin::Reply { draft_key } => {
            app.inline_composer.drafts.remove(&draft_key);
            clear_reply_error(app, &draft_key);
            if app
                .active_inline_reply_target()
                .is_some_and(|t| t.key() == draft_key)
            {
                app.inline_composer.multiline = false;
            }
        }
        SendOrigin::Composer(_) => {
            if matches!(app.overlay, OverlayState::Composer { pending: Some(id), .. } if id == action_id)
            {
                app.overlay = OverlayState::None;
            }
        }
    }
}

/// The send failed: put its text back where it was typed, focused, with a one-line error.
/// Returns false when the action wasn't a tracked send.
fn send_failed(app: &mut TuiApp, action_id: ActionId, message: &str) -> bool {
    let Some(sent) = take_send(app, action_id) else {
        return false;
    };
    let error = state::collapse_whitespace(message);
    match sent.origin {
        SendOrigin::Reply { draft_key } => {
            if matches!(app.overlay, OverlayState::None)
                && app
                    .active_inline_reply_target()
                    .is_some_and(|t| t.key() == draft_key)
            {
                focus_inline_reply_composer(app);
            }
            app.inline_composer.error = Some((draft_key, error));
        }
        SendOrigin::Composer(stashed) => {
            restore_failed_composer(app, action_id, *stashed, error);
        }
    }
    true
}

/// Show a failed composer send again with its text and error, unless another modal with its
/// own input is up (the banner carries the error then).
fn restore_failed_composer(
    app: &mut TuiApp,
    action_id: ActionId,
    stashed: OverlayState,
    error: String,
) {
    if let OverlayState::Composer {
        kind: ComposerKind::AnswerQuestion { question_id, .. },
        ..
    } = &stashed
    {
        // Not answered after all: allow answering it again (#163).
        app.pending_question_ids.remove(question_id);
    }
    match &mut app.overlay {
        OverlayState::Composer {
            pending,
            error: slot,
            ..
        } if *pending == Some(action_id) => {
            *pending = None;
            *slot = Some(error);
        }
        OverlayState::None
        | OverlayState::Help
        | OverlayState::QuickJump { .. }
        | OverlayState::ServerSwitcher { .. }
        | OverlayState::Approvals { .. } => {
            let mut restored = stashed;
            if let OverlayState::Composer {
                pending,
                error: slot,
                ..
            } = &mut restored
            {
                *pending = None;
                *slot = Some(error);
            }
            app.overlay = restored;
        }
        _ => {}
    }
}

/// One browser step-up runs at a time: a newer one drops the action an older one would have
/// replayed, so that send fails here. The new one's own send is marked as waiting on it.
fn step_up_started(app: &mut TuiApp, action_id: Option<ActionId>) {
    let superseded: Vec<ActionId> = app
        .pending_sends
        .iter()
        .filter(|p| p.awaiting_step_up && Some(p.action_id) != action_id)
        .map(|p| p.action_id)
        .collect();
    for id in superseded {
        send_failed(
            app,
            id,
            "Approval was replaced by a newer request: send it again.",
        );
    }
    for p in &mut app.pending_sends {
        if Some(p.action_id) == action_id {
            p.awaiting_step_up = true;
        }
    }
}

/// Approved: the engine now replays the action. Show its composer again as "Sending…" until
/// the replay's result arrives.
fn step_up_completed(app: &mut TuiApp) {
    let mut resumed = None;
    for p in &mut app.pending_sends {
        if std::mem::take(&mut p.awaiting_step_up)
            && let SendOrigin::Composer(stashed) = &p.origin
        {
            resumed = Some((p.action_id, stashed.clone()));
        }
    }
    if let Some((id, stashed)) = resumed
        && matches!(app.overlay, OverlayState::None)
    {
        let mut restored = *stashed;
        if let OverlayState::Composer { pending, .. } = &mut restored {
            *pending = Some(id);
        }
        app.overlay = restored;
    }
}

/// A step-up failed or was cancelled: every send waiting on it (or, before it started, the one
/// that asked for it) gets its text back. False when no tracked send was involved (`L` login).
fn fail_step_up_sends(app: &mut TuiApp, action_id: Option<ActionId>, message: &str) -> bool {
    let ids: Vec<ActionId> = app
        .pending_sends
        .iter()
        .filter(|p| p.awaiting_step_up || Some(p.action_id) == action_id)
        .map(|p| p.action_id)
        .collect();
    if ids.is_empty() {
        return false;
    }
    // The step-up is over: its modal makes way for the restored text.
    if matches!(app.overlay, OverlayState::HumanStepUp { .. }) {
        app.overlay = OverlayState::None;
    }
    for id in ids {
        send_failed(app, id, message);
    }
    true
}

/// Esc / click away from the step-up modal: stop polling and hand back any waiting draft.
fn cancel_step_up(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    let _ = cmd_tx.send(EngineCmd::CancelHumanStepUp);
    app.pending_question_ids.clear();
    app.overlay = OverlayState::None;
    fail_step_up_sends(
        app,
        None,
        "Approval cancelled: your text is kept, send it again when ready.",
    );
}

fn handle_overlay_key(app: &mut TuiApp, key: KeyEvent, cmd_tx: &Sender<EngineCmd>) {
    // Text fields own their keys (#158).
    match app.overlay {
        OverlayState::QuickJump { .. } => return handle_quick_jump_key(app, key, cmd_tx),
        OverlayState::Composer { .. } => return handle_composer_key(app, key, cmd_tx),
        _ => {}
    }
    match app.overlay.clone() {
        OverlayState::None => {}
        OverlayState::Help => match key.code {
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter => {
                app.overlay = OverlayState::None;
            }
            // Scrolling (#161); the renderer clamps to the content.
            KeyCode::Down | KeyCode::Char('j') => scroll_help(app, 1),
            KeyCode::Up | KeyCode::Char('k') => scroll_help(app, -1),
            KeyCode::PageDown => scroll_help(app, OVERLAY_PAGE),
            KeyCode::PageUp => scroll_help(app, -OVERLAY_PAGE),
            KeyCode::Home | KeyCode::Char('g') => app.overlay_scroll = 0,
            KeyCode::End | KeyCode::Char('G') => app.overlay_scroll = u16::MAX,
            _ => {}
        },
        OverlayState::HumanStepUp { .. } => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                cancel_step_up(app, cmd_tx);
            }
        }
        // #162: Enter or y confirms, Esc or n goes back to where the prompt came from.
        OverlayState::Confirm { action, back, .. } => match key.code {
            KeyCode::Enter | KeyCode::Char('y') => {
                confirm_action(app, *action, back.map(|b| *b), cmd_tx);
            }
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                app.overlay = back.map(|b| *b).unwrap_or_default();
            }
            _ => {}
        },
        OverlayState::Approvals { selected } => handle_approvals_key(app, key, selected, cmd_tx),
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
            // By page / to either end, without wrapping (#161).
            KeyCode::PageDown => scroll_overlay(app, OVERLAY_PAGE as isize),
            KeyCode::PageUp => scroll_overlay(app, -(OVERLAY_PAGE as isize)),
            KeyCode::Home | KeyCode::Char('g') => {
                app.overlay = OverlayState::ServerSwitcher { selected: 0 };
            }
            KeyCode::End | KeyCode::Char('G') => {
                let last = app.servers.len().saturating_sub(1);
                app.overlay = OverlayState::ServerSwitcher { selected: last };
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
        OverlayState::QuickJump { .. } | OverlayState::Composer { .. } => {}
    }
}

/// Send a confirmed action (#162). One that came from a composer (a reason, a title) is sent
/// as that composer's draft: it stays up "Sending…" and comes back with the error on failure.
fn confirm_action(
    app: &mut TuiApp,
    action: TuiAction,
    back: Option<OverlayState>,
    cmd_tx: &Sender<EngineCmd>,
) {
    if let Some(composer @ OverlayState::Composer { .. }) = back {
        app.overlay = composer;
        send_from_composer(app, action, cmd_tx);
        return;
    }
    app.overlay = OverlayState::None;
    let _ = cmd_tx.send(EngineCmd::ExecuteAction(action));
}

/// Approvals list keys (#162): j/k move; on a sign-off gate a / x / c approve, reject or
/// request changes (confirm, then human step-up); on a waiting agent o opens its task and d
/// dismisses the alert: its prompt is answered in the agent's own terminal.
fn handle_approvals_key(
    app: &mut TuiApp,
    key: KeyEvent,
    selected: usize,
    cmd_tx: &Sender<EngineCmd>,
) {
    let rows = app.approval_rows();
    let last = rows.len().saturating_sub(1);
    let selected = selected.min(last);
    let row = rows.get(selected).cloned();
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('V') => {
            app.overlay = OverlayState::None;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.overlay = OverlayState::Approvals {
                selected: (selected + 1).min(last),
            };
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.overlay = OverlayState::Approvals {
                selected: selected.saturating_sub(1),
            };
        }
        KeyCode::Char(c @ ('a' | 'x' | 'c')) => {
            let verdict = match c {
                'a' => ApprovalVerdict::Approved,
                'x' => ApprovalVerdict::Rejected,
                _ => ApprovalVerdict::ChangesRequested,
            };
            match row {
                Some(state::ApprovalRow::Gate {
                    item_id,
                    entity_kind,
                    entity_id,
                    label,
                    title,
                }) => {
                    let verb = actions::verdict_verb(verdict);
                    app.overlay = OverlayState::confirm(
                        format!(" {} {label}? ", capitalize(verb)),
                        vec![
                            title,
                            "🔒 Sign-off needs a human session (approve once in the browser)."
                                .into(),
                        ],
                        verb,
                        TuiAction::RecordApproval {
                            entity_kind,
                            entity_id,
                            label,
                            verdict,
                            inbox_item_id: Some(item_id),
                        },
                        Some(OverlayState::Approvals { selected }),
                    );
                }
                Some(state::ApprovalRow::Agent { handle, .. }) => {
                    app.set_status(format!(
                        "@{handle} is waiting on a permission prompt in its own terminal: answer it there (o opens its task)."
                    ));
                }
                None => {}
            }
        }
        KeyCode::Char('o') | KeyCode::Enter => {
            let task_id = match row {
                Some(state::ApprovalRow::Agent { task_id, .. }) => task_id,
                Some(state::ApprovalRow::Gate {
                    entity_kind: EntityKind::Task,
                    entity_id,
                    ..
                }) => Some(entity_id),
                _ => None,
            };
            match task_id {
                Some(tid) => {
                    app.overlay = OverlayState::None;
                    apply_jump_target(app, JumpTarget::Task(tid), cmd_tx);
                }
                None => app.set_status("No task to open for this approval."),
            }
        }
        KeyCode::Char('d') => {
            if let Some(state::ApprovalRow::Agent {
                alert_item_id: Some(item_id),
                ..
            }) = row
            {
                let _ = cmd_tx.send(EngineCmd::ExecuteAction(TuiAction::AckInboxItem {
                    item_id,
                }));
                app.set_status("Alert dismissed; it clears by itself once the agent resumes.");
            }
        }
        _ => {}
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn handle_quick_jump_key(app: &mut TuiApp, key: KeyEvent, cmd_tx: &Sender<EngineCmd>) {
    let OverlayState::QuickJump {
        query,
        results,
        selected,
        ..
    } = &mut app.overlay
    else {
        return;
    };
    match key.code {
        KeyCode::Esc => app.overlay = OverlayState::None,
        KeyCode::Down if !results.is_empty() => *selected = (*selected + 1) % results.len(),
        KeyCode::Up if !results.is_empty() => {
            *selected = (*selected + results.len() - 1) % results.len();
        }
        KeyCode::Enter => {
            if let Some(entry) = results.get(*selected).cloned() {
                app.overlay = OverlayState::None;
                apply_jump_target(app, entry.target, cmd_tx);
            }
        }
        _ => {
            if query.handle_key(&key, false) == Edit::Edited {
                quick_jump_query_changed(app, cmd_tx);
            }
        }
    }
}

/// Re-run the local filter and, from two characters on, the server search.
fn quick_jump_query_changed(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    let OverlayState::QuickJump { query, loading, .. } = &mut app.overlay else {
        return;
    };
    let query = query.as_str().to_string();
    let should_search = query.trim().len() >= 2;
    *loading = should_search;
    if should_search {
        let _ = cmd_tx.send(EngineCmd::Search { query });
    } else {
        app.last_search_hits.clear();
    }
    app.rebuild_quick_jump_results();
}

/// Composer modal keys (#158): readline editing; Enter (or Ctrl+S) submits; messages and answers
/// take Alt+Enter / Ctrl+J for a new line. While sending the text is locked and Esc only hides
/// the modal.
fn handle_composer_key(app: &mut TuiApp, key: KeyEvent, cmd_tx: &Sender<EngineCmd>) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let targets = app.task_targets().len();
    let OverlayState::Composer {
        kind,
        input,
        priority,
        hint,
        pending,
        error,
        form,
    } = &mut app.overlay
    else {
        return;
    };
    if pending.is_some() {
        if key.code == KeyCode::Esc {
            app.overlay = OverlayState::None;
            app.set_status("Still sending in the background; the text comes back if it fails.");
        }
        return;
    }
    // Ctrl+G: edit the focused field in $VISUAL / $EDITOR (#162).
    if ctrl && key.code == KeyCode::Char('g') {
        app.editor_request = Some(state::EditorTarget::Composer);
        return;
    }
    // The body of a task / decision composer (#162): multi-line, Enter adds a line, Ctrl+S
    // sends, ↑ on its first line goes back to the title.
    if let Some(form) = form.as_mut().filter(|f| f.body_focused) {
        let on_first_line = !form
            .body
            .as_str()
            .chars()
            .take(form.body.cursor())
            .any(|c| c == '\n');
        match key.code {
            KeyCode::Esc => app.overlay = OverlayState::None,
            KeyCode::Up if on_first_line => form.body_focused = false,
            KeyCode::BackTab => form.body_focused = false,
            KeyCode::Char('s') if ctrl => submit_composer(app, cmd_tx),
            KeyCode::Enter if ctrl => submit_composer(app, cmd_tx),
            KeyCode::Enter => {
                form.body.insert_char('\n');
                *error = None;
            }
            KeyCode::Char('t') if ctrl && targets > 1 && *kind == ComposerKind::NewTask => {
                form.target = (form.target + 1) % targets;
            }
            KeyCode::Tab if kind.has_priority() => {
                *priority = (*priority + 1) % 4;
                *hint = task_form_hint(*priority);
            }
            _ => {
                if form.body.handle_key(&key, true) == Edit::Edited {
                    *error = None;
                }
            }
        }
        return;
    }
    let multiline = kind.allows_newlines();
    match key.code {
        KeyCode::Esc => app.overlay = OverlayState::None,
        KeyCode::Down if form.is_some() => {
            if let Some(form) = form.as_mut() {
                form.body_focused = true;
            }
        }
        KeyCode::Char('t') if ctrl && targets > 1 && matches!(kind, ComposerKind::NewTask) => {
            if let Some(form) = form.as_mut() {
                form.target = (form.target + 1) % targets;
            }
        }
        KeyCode::Tab if matches!(kind, ComposerKind::NewTask) => {
            *priority = (*priority + 1) % 4;
            *hint = format!("Priority: P{priority} (press Tab to cycle P0..P3)");
        }
        KeyCode::Tab if kind.has_priority() => {
            *priority = (*priority + 1) % 4;
            *hint = task_form_hint(*priority);
        }
        KeyCode::Char('j') if ctrl && multiline => {
            input.insert_char('\n');
            *error = None;
        }
        KeyCode::Enter if (alt || shift) && multiline => {
            input.insert_char('\n');
            *error = None;
        }
        KeyCode::Enter => submit_composer(app, cmd_tx),
        KeyCode::Char('s') if ctrl => submit_composer(app, cmd_tx),
        _ => {
            if input.handle_key(&key, multiline) == Edit::Edited {
                *error = None;
                if *kind == ComposerKind::NewRoom {
                    *hint = room_slug_hint(input.as_str());
                }
            }
        }
    }
}

fn submit_composer(app: &mut TuiApp, cmd_tx: &Sender<EngineCmd>) {
    let OverlayState::Composer {
        kind,
        input,
        priority,
        pending: None,
        form,
        ..
    } = &app.overlay
    else {
        return;
    };
    let (kind, priority) = (kind.clone(), *priority);
    let trimmed = input.as_str().trim().to_string();
    let body = form
        .as_ref()
        .map(|f| f.body.as_str().trim().to_string())
        .unwrap_or_default();
    let target = form
        .as_ref()
        .and_then(|f| app.task_targets().into_iter().nth(f.target))
        .filter(|t| t.epic_id.is_some() || t.milestone_id.is_some());
    // The Board filter applies locally; an empty one clears it (#162).
    if kind == ComposerKind::BoardFilter {
        app.overlay = OverlayState::None;
        let filter = state::BoardFilter::parse(&trimmed);
        app.set_status(match &filter {
            Some(f) => format!("Board filtered: {} (f to change, empty clears)", f.raw),
            None => "Board filter cleared".to_string(),
        });
        app.change_lists(|a| a.board_filter = filter);
        request_active_lazy_details(app, cmd_tx);
        return;
    }
    let allow_empty = matches!(kind, ComposerKind::PauseProject);
    if trimmed.is_empty() && !allow_empty {
        return;
    }
    // Irreversible ones ask first; Esc / n on the prompt comes back here with the text (#162).
    let confirm = match &kind {
        ComposerKind::CancelTask { task_id, code } => Some((
            format!(" Cancel #{code}? "),
            "cancel task",
            TuiAction::TransitionTask {
                task_id: task_id.clone(),
                status: TaskStatus::Cancelled,
                reason: Some(trimmed.clone()),
            },
        )),
        ComposerKind::RetireQuestion {
            question_id, code, ..
        } => Some((
            format!(" Retire {code}? "),
            "retire",
            TuiAction::RetireQuestion {
                question_id: question_id.clone(),
                code: code.clone(),
                reason: trimmed.clone(),
            },
        )),
        ComposerKind::NewDecision {
            supersedes: Some((old_id, code)),
        } => Some((
            format!(" Supersede {code}? "),
            "supersede",
            TuiAction::CreateDecision {
                title: trimmed.clone(),
                body: body.clone(),
                supersedes: Some(old_id.clone()),
            },
        )),
        _ => None,
    };
    if let Some((title, label, action)) = confirm {
        let reason = match &kind {
            ComposerKind::NewDecision { .. } => format!("New decision: {trimmed}"),
            _ => format!("Reason: {trimmed}"),
        };
        let what = match &kind {
            ComposerKind::RetireQuestion { title, .. } => title.clone(),
            ComposerKind::NewDecision { .. } => {
                "The old decision is marked superseded by this one.".to_string()
            }
            _ => "The task is cancelled; it leaves the open Board.".to_string(),
        };
        let back = app.overlay.clone();
        app.overlay = OverlayState::confirm(title, vec![what, reason], label, action, Some(back));
        return;
    }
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
            description: body,
            epic_id: target.as_ref().and_then(|t| t.epic_id.clone()),
            milestone_id: target.and_then(|t| t.milestone_id),
        },
        ComposerKind::NewSubtask { parent_id, .. } => TuiAction::CreateSubtask {
            parent_id,
            title: trimmed,
            priority,
            description: body,
        },
        ComposerKind::EditTask {
            task_id,
            code,
            priority: before,
        } => TuiAction::UpdateTask {
            task_id,
            code,
            title: trimmed,
            description: body,
            priority: (priority != before).then_some(priority),
        },
        ComposerKind::NewDecision { supersedes: None } => TuiAction::CreateDecision {
            title: trimmed,
            body,
            supersedes: None,
        },
        // Routed to a confirm or applied locally above.
        ComposerKind::CancelTask { .. }
        | ComposerKind::RetireQuestion { .. }
        | ComposerKind::NewDecision { .. }
        | ComposerKind::BoardFilter => return,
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
    send_from_composer(app, action, cmd_tx);
}

/// Send `action` as the open composer's draft: the modal stays up ("Sending…") with its text
/// until the engine reports back (#158).
fn send_from_composer(app: &mut TuiApp, action: TuiAction, cmd_tx: &Sender<EngineCmd>) {
    let mut stashed = app.overlay.clone();
    if let OverlayState::Composer { error, .. } = &mut stashed {
        *error = None;
    }
    let id = track_send(app, &action, SendOrigin::Composer(Box::new(stashed)));
    if let OverlayState::Composer { pending, error, .. } = &mut app.overlay {
        *pending = Some(id);
        *error = None;
    }
    let _ = cmd_tx.send(EngineCmd::ExecuteAction(action));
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
        JumpTarget::Artifact(aid) => {
            app.active_view = ActiveView::Artifacts;
            if let Some(pos) = app
                .visible_artifacts()
                .iter()
                .position(|a| a.artifact.id.0 == aid)
            {
                app.artifact_state.select(Some(pos));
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
        ActiveView::Artifacts => {
            let len = app.visible_artifacts().len();
            step_list(&mut app.artifact_state, len, delta);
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
        ActiveView::Artifacts => {
            let len = app.visible_artifacts().len();
            if len > 0 {
                app.artifact_state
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

/// Mouse wheel (#161): an open overlay takes it; otherwise it scrolls whatever is under the
/// pointer: the sidebar's project cursor, the Rooms column's room, a list's selection, or the
/// detail / chat pane. Only the sidebar takes focus, so its cursor shows.
fn handle_wheel(app: &mut TuiApp, mouse: &MouseEvent, cmd_tx: &Sender<EngineCmd>) {
    let delta: isize = if matches!(mouse.kind, MouseEventKind::ScrollDown) {
        1
    } else {
        -1
    };
    if !matches!(app.overlay, OverlayState::None) {
        scroll_overlay(app, delta);
        return;
    }
    let (col, row) = (mouse.column, mouse.row);
    if app.over_pane(col, row, FocusZone::SidebarProjects) {
        app.focus = FocusZone::SidebarProjects;
        step_selection(app, delta, cmd_tx);
        return;
    }
    if app.over_pane(col, row, FocusZone::RoomsList) {
        step_room(app, delta, cmd_tx);
        return;
    }
    let hit = app.hit_test(col, row);
    let over_inspector = matches!(
        hit,
        Some(
            ClickTarget::SelectSecondaryRow(_)
                | ClickTarget::FocusInlineComposer
                | ClickTarget::ToggleInlineMultiline
                | ClickTarget::SelectBoardInspectorTab(_)
                | ClickTarget::JumpToNewest
        )
    ) || (hit.is_none() && app.focus == FocusZone::MainSecondary);
    if over_inspector {
        scroll_inspector(app, if delta > 0 { 3 } else { -3 });
    } else {
        // A list under the pointer scrolls even while the sidebar has focus.
        if app.focus == FocusZone::SidebarProjects {
            app.focus = FocusZone::MainList;
        }
        move_selection(app, delta, cmd_tx);
    }
}

/// Rows PgUp / PgDn move in Help and the Server Switcher.
const OVERLAY_PAGE: i16 = 10;

fn scroll_help(app: &mut TuiApp, rows: i16) {
    app.overlay_scroll = app.overlay_scroll.saturating_add_signed(rows);
}

/// Wheel or PgUp/PgDn inside an overlay: Help scrolls (clamped when drawn), pickers move their
/// selection. Other modals have nothing to scroll.
fn scroll_overlay(app: &mut TuiApp, delta: isize) {
    let approvals_last = if matches!(app.overlay, OverlayState::Approvals { .. }) {
        app.approval_rows().len().saturating_sub(1)
    } else {
        0
    };
    match &mut app.overlay {
        OverlayState::Help => {
            let step = i16::try_from(delta.saturating_mul(3)).unwrap_or(OVERLAY_PAGE);
            scroll_help(app, step);
        }
        OverlayState::ServerSwitcher { selected } => {
            let last = app.servers.len().saturating_sub(1);
            *selected = selected.saturating_add_signed(delta).min(last);
        }
        OverlayState::QuickJump {
            selected, results, ..
        } => {
            let last = results.len().saturating_sub(1);
            *selected = selected.saturating_add_signed(delta).min(last);
        }
        OverlayState::Approvals { selected } => {
            *selected = selected.saturating_add_signed(delta).min(approvals_last);
        }
        _ => {}
    }
}

pub fn handle_mouse(app: &mut TuiApp, mouse: MouseEvent, cmd_tx: &Sender<EngineCmd>) {
    match mouse.kind {
        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => handle_wheel(app, &mouse, cmd_tx),
        MouseEventKind::Down(MouseButton::Left) => {
            let Some(target) = app.hit_test(mouse.column, mouse.row) else {
                app.inline_composer.focused = false;
                return;
            };
            if !matches!(
                target,
                ClickTarget::FocusInlineComposer
                    | ClickTarget::ToggleInlineMultiline
                    | ClickTarget::MentionCandidate(_)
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
                        ActiveView::Artifacts => app.artifact_state.select(Some(idx)),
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
                ClickTarget::ToggleSidebar => toggle_sidebar(app),
                ClickTarget::OpenQuickJump => open_quick_jump(app),
                ClickTarget::OpenServerSwitcher => {
                    app.overlay = OverlayState::ServerSwitcher {
                        selected: app.active_server_idx,
                    };
                }
                ClickTarget::OpenHelp => open_help(app),
                ClickTarget::TriggerHumanLogin => {
                    let _ = cmd_tx.send(EngineCmd::StartHumanStepUp {
                        action_hint: "interactive TUI human session".into(),
                        pending_action: None,
                    });
                }
                ClickTarget::CloseOverlay => {
                    if matches!(app.overlay, OverlayState::HumanStepUp { .. }) {
                        cancel_step_up(app, cmd_tx);
                    }
                    // A confirm goes back to the composer / picker it came from (#162).
                    app.overlay = match std::mem::take(&mut app.overlay) {
                        OverlayState::Confirm { back, .. } => back.map(|b| *b).unwrap_or_default(),
                        _ => OverlayState::None,
                    };
                }
                ClickTarget::QuickJumpRow(idx) => {
                    if let OverlayState::QuickJump { ref results, .. } = app.overlay
                        && let Some(entry) = results.get(idx).cloned()
                    {
                        app.overlay = OverlayState::None;
                        apply_jump_target(app, entry.target, cmd_tx);
                    }
                }
                ClickTarget::JumpToNewest => app.inspector_scroll = 0,
                ClickTarget::MentionCandidate(idx) => {
                    if let (Some(popup), Some(target)) =
                        (app.mention_popup(), app.active_inline_reply_target())
                    {
                        complete_mention(app, &target.key(), &popup, idx);
                    }
                }
                ClickTarget::Pane(zone) => {
                    if app.focus_zones().contains(&zone) {
                        app.focus = zone;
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
        let mut created = None;
        while let Ok(cmd) = rx.try_recv() {
            if let EngineCmd::ExecuteAction(
                ref action @ TuiAction::CreateTask {
                    ref title,
                    priority,
                    ..
                },
            ) = cmd
            {
                assert_eq!(title, "Ship TUI");
                assert_eq!(priority, 3);
                created = Some(action.id());
            }
        }
        let created = created.expect("CreateTask sent");
        // The composer stays up ("Sending…") until the engine confirms (#158).
        assert!(matches!(
            app.overlay,
            OverlayState::Composer {
                pending: Some(_),
                ..
            }
        ));
        apply_engine_event(
            &mut app,
            EngineEvent::ActionSucceeded {
                message: "Created task #9".into(),
                action_id: created,
            },
            &tx,
        );
        assert_eq!(app.overlay, OverlayState::None);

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
                description: String::new(),
                epic_id: None,
                milestone_id: None,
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
            if let EngineCmd::ExecuteAction(
                ref action @ TuiAction::PostThreadMessage {
                    ref thread_id,
                    ref body,
                },
            ) = cmd
            {
                sent = Some((thread_id.clone(), body.clone(), action.id()));
            }
        }
        let (thread_id, body, sent_id) = sent.expect("reply sent");
        assert_eq!(
            (thread_id.as_str(), body.as_str()),
            ("thr_planning", "Hello room")
        );
        // The draft stays until the engine confirms it (#158).
        assert_eq!(
            app.inline_composer.draft("thread:thr_planning"),
            "Hello room"
        );
        apply_engine_event(
            &mut app,
            EngineEvent::ActionSucceeded {
                message: "Message sent".into(),
                action_id: sent_id,
            },
            &tx,
        );
        assert_eq!(app.inline_composer.draft("thread:thr_planning"), "");

        // Toggle multiline with Ctrl+O (#158): Enter inserts newline, Ctrl+S sends.
        handle_key(&mut app, press(KeyCode::Char('c')), &tx);
        handle_key(&mut app, ctrl('o'), &tx);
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
        // 60 columns: the sidebar collapses on its own (#161), and even `b` can't fit it in.
        app.set_viewport(60, 30);
        assert!(!app.sidebar_visible());
        handle_key(&mut app, press(KeyCode::Char('b')), &tx);
        assert!(
            app.sidebar_open && !app.sidebar_visible(),
            "open but not drawn"
        );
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

    /// The engine reports `action` done (composers close only then, #158).
    fn succeed(app: &mut TuiApp, action: &TuiAction, tx: &Sender<EngineCmd>) {
        apply_engine_event(
            app,
            EngineEvent::ActionSucceeded {
                message: "ok".into(),
                action_id: action.id(),
            },
            tx,
        );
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
        let actions = executed(drain(&rx));
        assert!(
            matches!(
                actions.as_slice(),
                [TuiAction::CreateThread { room_id, title }]
                    if room_id == "rm_general" && title == "Kickoff"
            ),
            "{actions:?}"
        );
        succeed(&mut app, &actions[0], &tx);
        assert_eq!(app.overlay, OverlayState::None);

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
        let actions = executed(drain(&rx));
        assert!(
            matches!(
                actions.as_slice(),
                [TuiAction::CreateRoom { name, slug }]
                    if name == "Release Planning!" && slug == "release-planning"
            ),
            "{actions:?}"
        );
        succeed(&mut app, &actions[0], &tx);
        assert_eq!(app.overlay, OverlayState::None);

        // Outside Rooms N never creates a room: on the Board it adds a subtask (#162).
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        handle_key(&mut app, press(KeyCode::Char('N')), &tx);
        assert!(
            matches!(
                app.overlay,
                OverlayState::Composer {
                    kind: ComposerKind::NewSubtask { .. },
                    ..
                }
            ),
            "{:?}",
            app.overlay
        );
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

    // -- #158 text entry: paste, readline keys, safe draft send ------------------------------

    const REPLY_KEY: &str = "thread:thr_planning";

    fn alt_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    /// Fixture in Rooms with the reply box of `thr_planning` focused and the command queue empty.
    fn focused_reply_box() -> (TuiApp, Sender<EngineCmd>, mpsc::Receiver<EngineCmd>) {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        handle_key(&mut app, press(KeyCode::Char('c')), &tx);
        assert!(app.inline_composer.focused);
        drain(&rx);
        (app, tx, rx)
    }

    fn reply_cursor(app: &TuiApp) -> usize {
        app.inline_composer
            .input(REPLY_KEY)
            .map_or(0, text_input::TextInput::cursor)
    }

    fn the_one_action(rx: &mpsc::Receiver<EngineCmd>) -> TuiAction {
        let mut actions = executed(drain(rx));
        assert_eq!(actions.len(), 1, "exactly one action sent: {actions:?}");
        actions.remove(0)
    }

    #[test]
    fn paste_into_reply_box_inserts_at_cursor_switches_to_multiline_and_never_sends() {
        let (mut app, tx, rx) = focused_reply_box();
        type_text(&mut app, "ab", &tx);
        handle_key(&mut app, press(KeyCode::Left), &tx);

        handle_paste(&mut app, "one line", &tx);
        assert_eq!(app.inline_composer.draft(REPLY_KEY), "aone lineb");
        assert!(!app.inline_composer.multiline, "no newline: stays 1-line");

        handle_paste(&mut app, "x\r\ny\rz\n", &tx);
        assert_eq!(app.inline_composer.draft(REPLY_KEY), "aone linex\ny\nz\nb");
        assert_eq!(reply_cursor(&app), "aone linex\ny\nz\n".chars().count());
        assert!(app.inline_composer.multiline, "pasted newline: multiline");
        assert!(app.inline_composer.focused);
        assert!(executed(drain(&rx)).is_empty(), "a paste never sends");
    }

    #[test]
    fn paste_into_quick_jump_and_title_fields_flattens_newlines() {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, ctrl('k'), &tx);
        handle_paste(&mut app, "ship\r\nthe tui", &tx);
        let OverlayState::QuickJump { ref query, .. } = app.overlay else {
            panic!("quick jump closed");
        };
        assert_eq!(query.as_str(), "ship the tui");
        assert!(
            drain(&rx)
                .iter()
                .any(|c| matches!(c, EngineCmd::Search { query } if query == "ship the tui"))
        );

        // Titles are one line; answers keep their lines. Nothing is sent either way.
        app.overlay = OverlayState::None;
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        handle_key(&mut app, press(KeyCode::Char('n')), &tx);
        handle_paste(&mut app, "Fix\nthe\tbug", &tx);
        let OverlayState::Composer { ref input, .. } = app.overlay else {
            panic!("composer closed");
        };
        assert_eq!(input.as_str(), "Fix the    bug");

        app.overlay = OverlayState::None;
        handle_key(&mut app, press(KeyCode::Char('3')), &tx);
        handle_key(&mut app, press(KeyCode::Char('a')), &tx);
        handle_paste(&mut app, "Yes.\r\nShip it.", &tx);
        let OverlayState::Composer { ref input, .. } = app.overlay else {
            panic!("composer closed");
        };
        assert_eq!(input.as_str(), "Yes.\nShip it.");
        assert!(executed(drain(&rx)).is_empty(), "a paste never sends");
    }

    #[test]
    fn ctrl_e_is_end_of_line_and_ctrl_o_toggles_multiline() {
        let (mut app, tx, rx) = focused_reply_box();
        type_text(&mut app, "hello world", &tx);
        handle_key(&mut app, ctrl('a'), &tx);
        assert_eq!(reply_cursor(&app), 0);
        handle_key(&mut app, ctrl('e'), &tx);
        assert_eq!(reply_cursor(&app), 11, "Ctrl+E moves to the line end");
        assert!(!app.inline_composer.multiline, "Ctrl+E no longer toggles");

        // Word keys, and Ctrl+K deletes to the end inside the box (not Quick Jump).
        handle_key(&mut app, alt_key(KeyCode::Left), &tx);
        assert_eq!(reply_cursor(&app), 6);
        handle_key(&mut app, ctrl('k'), &tx);
        assert_eq!(app.inline_composer.draft(REPLY_KEY), "hello ");
        assert_eq!(app.overlay, OverlayState::None);
        handle_key(&mut app, ctrl('w'), &tx);
        assert_eq!(app.inline_composer.draft(REPLY_KEY), "");

        handle_key(&mut app, ctrl('o'), &tx);
        assert!(app.inline_composer.multiline, "Ctrl+O toggles multiline");
        handle_key(&mut app, ctrl('o'), &tx);
        assert!(!app.inline_composer.multiline);

        // Alt+Enter adds a line and switches; Enter then adds lines and Ctrl+S sends.
        type_text(&mut app, "one", &tx);
        handle_key(&mut app, alt_key(KeyCode::Enter), &tx);
        assert!(app.inline_composer.multiline);
        type_text(&mut app, "two", &tx);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        type_text(&mut app, "three", &tx);
        assert!(executed(drain(&rx)).is_empty());
        handle_key(&mut app, ctrl('s'), &tx);
        assert!(matches!(
            the_one_action(&rx),
            TuiAction::PostThreadMessage { body, .. } if body == "one\ntwo\nthree"
        ));
    }

    #[test]
    fn reply_draft_is_kept_until_success_and_restored_focused_on_failure() {
        let (mut app, tx, rx) = focused_reply_box();
        type_text(&mut app, "hello", &tx);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let action = the_one_action(&rx);
        assert_eq!(
            app.inline_composer.draft(REPLY_KEY),
            "hello",
            "kept while sending"
        );
        assert!(app.reply_sending(REPLY_KEY));

        apply_engine_event(
            &mut app,
            EngineEvent::ActionFailed {
                message: "HTTP 500\n  boom".into(),
                action_id: action.id(),
            },
            &tx,
        );
        assert!(!app.reply_sending(REPLY_KEY));
        assert_eq!(
            app.inline_composer.draft(REPLY_KEY),
            "hello",
            "draft intact"
        );
        assert!(app.inline_composer.focused, "draft focused again");
        assert_eq!(app.focus, FocusZone::MainSecondary);
        assert_eq!(
            app.inline_composer.error_for(REPLY_KEY),
            Some("HTTP 500 boom"),
            "one-line error"
        );

        // Fixing the text clears the error; a resend that succeeds clears the draft.
        type_text(&mut app, "!", &tx);
        assert_eq!(app.inline_composer.error_for(REPLY_KEY), None);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let action = the_one_action(&rx);
        apply_engine_event(
            &mut app,
            EngineEvent::ActionSucceeded {
                message: "Message sent".into(),
                action_id: action.id(),
            },
            &tx,
        );
        assert!(!app.reply_sending(REPLY_KEY));
        assert_eq!(app.inline_composer.draft(REPLY_KEY), "");
    }

    #[test]
    fn reply_double_submit_is_blocked_while_sending() {
        let (mut app, tx, rx) = focused_reply_box();
        type_text(&mut app, "once", &tx);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let action = the_one_action(&rx);

        // Back in the box: Enter, Ctrl+S and typing do nothing until the server answers.
        handle_key(&mut app, press(KeyCode::Char('c')), &tx);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        handle_key(&mut app, ctrl('s'), &tx);
        type_text(&mut app, "x", &tx);
        handle_paste(&mut app, "pasted", &tx);
        assert!(executed(drain(&rx)).is_empty(), "no second send");
        assert_eq!(app.inline_composer.draft(REPLY_KEY), "once");

        // An unrelated result doesn't unlock it; its own does.
        apply_engine_event(
            &mut app,
            EngineEvent::ActionSucceeded {
                message: "Task started".into(),
                action_id: action.id().wrapping_add(1),
            },
            &tx,
        );
        assert!(app.reply_sending(REPLY_KEY));
        apply_engine_event(
            &mut app,
            EngineEvent::ActionSucceeded {
                message: "Message sent".into(),
                action_id: action.id(),
            },
            &tx,
        );
        assert!(!app.reply_sending(REPLY_KEY));
    }

    #[test]
    fn composer_stays_open_while_sending_and_keeps_text_on_failure() {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('2')), &tx);
        handle_key(&mut app, press(KeyCode::Char('n')), &tx);
        type_text(&mut app, "Ship it", &tx);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let action = the_one_action(&rx);
        assert!(matches!(
            app.overlay,
            OverlayState::Composer { pending: Some(id), ref input, .. }
                if id == action.id() && input.as_str() == "Ship it"
        ));
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        type_text(&mut app, "x", &tx);
        assert!(executed(drain(&rx)).is_empty(), "locked while sending");

        apply_engine_event(
            &mut app,
            EngineEvent::ActionFailed {
                message: "HTTP 422 title too long".into(),
                action_id: action.id(),
            },
            &tx,
        );
        let OverlayState::Composer {
            ref input,
            pending,
            ref error,
            ..
        } = app.overlay
        else {
            panic!("composer closed on failure");
        };
        assert_eq!(input.as_str(), "Ship it");
        assert_eq!(pending, None);
        assert_eq!(error.as_deref(), Some("HTTP 422 title too long"));

        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let action = the_one_action(&rx);
        apply_engine_event(
            &mut app,
            EngineEvent::ActionSucceeded {
                message: "Created task #9".into(),
                action_id: action.id(),
            },
            &tx,
        );
        assert_eq!(app.overlay, OverlayState::None, "closed on success");
        assert!(app.pending_sends.is_empty());
    }

    #[test]
    fn answer_survives_a_cancelled_or_failed_step_up_and_replays_after_approval() {
        let (tx, rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('3')), &tx);
        handle_key(&mut app, press(KeyCode::Char('a')), &tx);
        type_text(&mut app, "Yes", &tx);
        let started = |app: &mut TuiApp, id| {
            apply_engine_event(
                app,
                EngineEvent::HumanStepUpStarted {
                    action_hint: "answer Q71".into(),
                    user_code: "ABCD-EFGH".into(),
                    verification_uri: "http://127.0.0.1:7421/device".into(),
                    action_id: Some(id),
                },
                &tx,
            );
        };
        let answer_text = |app: &TuiApp| match &app.overlay {
            OverlayState::Composer {
                input,
                pending: None,
                error: Some(_),
                ..
            } => input.as_str().to_string(),
            other => panic!("expected the answer back with an error, got {other:?}"),
        };

        // Cancelled in the step-up modal: the answer comes back with the error.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let id = the_one_action(&rx).id();
        started(&mut app, id);
        assert!(matches!(app.overlay, OverlayState::HumanStepUp { .. }));
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert!(
            drain(&rx)
                .iter()
                .any(|c| matches!(c, EngineCmd::CancelHumanStepUp))
        );
        assert_eq!(answer_text(&app), "Yes");
        assert!(app.pending_sends.is_empty());

        // Approval failed in the browser: same.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let id = the_one_action(&rx).id();
        started(&mut app, id);
        apply_engine_event(
            &mut app,
            EngineEvent::HumanStepUpFailed {
                error: "Human step-up denied in browser".into(),
                action_id: None,
            },
            &tx,
        );
        assert_eq!(answer_text(&app), "Yes");

        // Step-up couldn't even start: same.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let id = the_one_action(&rx).id();
        apply_engine_event(
            &mut app,
            EngineEvent::HumanStepUpFailed {
                error: "connection refused".into(),
                action_id: Some(id),
            },
            &tx,
        );
        assert_eq!(answer_text(&app), "Yes");

        // Approved: the composer shows "Sending…" until the replayed answer succeeds.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let id = the_one_action(&rx).id();
        started(&mut app, id);
        apply_engine_event(
            &mut app,
            EngineEvent::HumanStepUpCompleted {
                server_idx: 0,
                handle: "maya".into(),
            },
            &tx,
        );
        assert!(matches!(
            app.overlay,
            OverlayState::Composer { pending: Some(p), .. } if p == id
        ));
        apply_engine_event(
            &mut app,
            EngineEvent::ActionSucceeded {
                message: "Answered Q71".into(),
                action_id: id,
            },
            &tx,
        );
        assert_eq!(app.overlay, OverlayState::None);
        assert!(app.pending_sends.is_empty());
    }

    #[test]
    fn reply_comes_back_focused_when_its_step_up_is_cancelled() {
        let (mut app, tx, rx) = focused_reply_box();
        type_text(&mut app, "as a human", &tx);
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        let id = the_one_action(&rx).id();
        apply_engine_event(
            &mut app,
            EngineEvent::HumanStepUpStarted {
                action_hint: "chat as human".into(),
                user_code: "ABCD-EFGH".into(),
                verification_uri: "http://127.0.0.1:7421/device".into(),
                action_id: Some(id),
            },
            &tx,
        );
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert_eq!(app.overlay, OverlayState::None);
        assert!(!app.reply_sending(REPLY_KEY));
        assert_eq!(app.inline_composer.draft(REPLY_KEY), "as a human");
        assert!(app.inline_composer.focused);
        assert!(app.inline_composer.error_for(REPLY_KEY).is_some());
    }

    #[test]
    fn capital_t_cycles_theme_presets_and_says_which() {
        use theme::Preset;
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        assert_eq!(app.theme, Preset::TerminalDefault);
        handle_key(&mut app, press(KeyCode::Char('T')), &tx);
        assert_eq!(app.theme, Preset::Light);
        assert!(
            app.status_banner
                .as_ref()
                .is_some_and(|(m, _)| m.contains("Theme: Light")),
            "{:?}",
            app.status_banner
        );
        for _ in 1..Preset::ALL.len() {
            handle_key(&mut app, press(KeyCode::Char('T')), &tx);
        }
        assert_eq!(app.theme, Preset::TerminalDefault, "wraps around");

        // Typing a capital T into the reply box is text, not a theme switch.
        app.active_view = ActiveView::Rooms;
        app.inline_composer.focused = true;
        handle_key(&mut app, press(KeyCode::Char('T')), &tx);
        assert_eq!(app.theme, Preset::TerminalDefault);
    }

    #[test]
    fn terminal_setup_enables_and_restore_disables_bracketed_paste() {
        let mut enter = Vec::new();
        write_enter_sequence(&mut enter).expect("enter sequence");
        let enter = String::from_utf8_lossy(&enter);
        assert!(
            enter.contains("\x1b[?2004h"),
            "bracketed paste on: {enter:?}"
        );
        assert!(enter.contains("\x1b[?1049h"), "alternate screen: {enter:?}");

        let mut restore = Vec::new();
        write_restore_sequence(&mut restore).expect("restore sequence");
        let restore = String::from_utf8_lossy(&restore);
        assert!(
            restore.contains("\x1b[?2004l"),
            "bracketed paste off: {restore:?}"
        );
        assert!(restore.contains("\x1b[?1049l"), "main screen: {restore:?}");
        assert!(restore.contains("\x1b[?25h"), "cursor shown: {restore:?}");
    }

    // -- #161: responsive layout, scrolling, mouse, clipboard, mentions ------------------------

    #[test]
    fn sidebar_auto_collapses_below_116_columns_and_b_wins_until_a_resize_crosses_it() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        app.set_viewport(100, 30);
        assert!(!app.sidebar_visible(), "auto-collapsed below 116 columns");
        handle_key(&mut app, press(KeyCode::Char('b')), &tx);
        assert!(app.sidebar_visible(), "b shows it anyway");
        app.set_viewport(110, 30);
        assert!(
            app.sidebar_visible(),
            "a narrow-to-narrow resize keeps b's choice"
        );
        app.set_viewport(130, 30);
        assert!(app.sidebar_visible());
        handle_key(&mut app, press(KeyCode::Char('b')), &tx);
        assert!(!app.sidebar_visible(), "b hides it on a wide terminal");
        app.set_viewport(150, 40);
        assert!(
            !app.sidebar_visible(),
            "wide-to-wide resize keeps b's choice"
        );
        app.set_viewport(100, 30);
        app.set_viewport(130, 30);
        assert!(
            app.sidebar_visible(),
            "crossing 116 again goes back to automatic"
        );

        // The focus guard (#159) still keeps focus off the collapsed sidebar.
        handle_key(&mut app, press(KeyCode::Char('[')), &tx);
        assert_eq!(app.focus, FocusZone::SidebarProjects);
        app.set_viewport(100, 30);
        assert_eq!(app.focus, FocusZone::MainList);
    }

    #[test]
    fn g_or_a_click_on_the_newer_pill_jumps_a_scrolled_up_chat_down() {
        use crate::tui::views::test_support::{AGENT_A, HUMAN, draw, find, message};
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        app.active_thread_messages = (1..=30).map(|i| message(i, HUMAN, "old")).collect();
        let _ = draw(&mut app, 150, 30);
        app.inspector_scroll = 5;
        let _ = draw(&mut app, 150, 30);
        app.active_thread_messages
            .push(message(31, AGENT_A, "new one"));
        let _ = draw(&mut app, 150, 30);
        assert_eq!(app.chat_newer, 1);
        assert_eq!(app.focus, FocusZone::MainList, "threads list focused");
        handle_key(&mut app, press(KeyCode::Char('G')), &tx);
        assert_eq!(app.inspector_scroll, 0, "G jumped to the newest message");
        assert_eq!(
            app.thread_state.selected(),
            Some(0),
            "not to the last thread"
        );
        let buf = draw(&mut app, 150, 30);
        assert!(find(&buf, "newer").is_none());

        // Without a pill, G keeps its list meaning; the pill is clickable too.
        app.inspector_scroll = 4;
        let _ = draw(&mut app, 150, 30);
        app.active_thread_messages
            .push(message(32, AGENT_A, "another"));
        let buf = draw(&mut app, 150, 30);
        let (x, y) = find(&buf, "↓ 1 newer").expect("pill");
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x + 2,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, click, &tx);
        assert_eq!(app.inspector_scroll, 0);
    }

    #[test]
    fn the_wheel_scrolls_the_overlay_sidebar_or_rooms_column_under_the_pointer() {
        use crate::tui::views::test_support::{draw, find};
        use estado_core::ids::ThreadId;
        let (tx, _rx) = mpsc::channel();
        let wheel = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let down = MouseEventKind::ScrollDown;
        let mut app = two_room_app();
        let mut snap = app.snapshot.clone().expect("snapshot");
        let mut second = snap.threads[0].clone();
        second.id = ThreadId("thr_second".into());
        second.title = "second thread".into();
        snap.threads.push(second);
        app.apply_snapshot(snap);
        let _ = draw(&mut app, 150, 40);
        let board = app.board_state.selected();

        // An open overlay takes the wheel; the board behind it never moves.
        handle_key(&mut app, press(KeyCode::Char('?')), &tx);
        let buf = draw(&mut app, 150, 24);
        let (x, y) = find(&buf, "NAVIGATION").expect("help open");
        handle_mouse(&mut app, wheel(down, x, y), &tx);
        assert_eq!(app.overlay_scroll, 3, "help scrolled");
        assert_eq!(app.board_state.selected(), board);
        assert_eq!(app.inspector_scroll, 0);
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        handle_key(&mut app, press(KeyCode::Char('S')), &tx);
        let _ = draw(&mut app, 150, 40);
        handle_mouse(&mut app, wheel(down, 2, 2), &tx);
        assert_eq!(app.overlay, OverlayState::ServerSwitcher { selected: 1 });
        assert_eq!(app.board_state.selected(), board);
        handle_key(&mut app, press(KeyCode::Esc), &tx);

        // Over the sidebar (even its blank rows) the wheel moves the project cursor.
        let buf = draw(&mut app, 150, 40);
        let (x, y) = find(&buf, "PROJECTS").expect("sidebar");
        handle_mouse(&mut app, wheel(down, x + 2, y + 4), &tx);
        assert_eq!(app.focus, FocusZone::SidebarProjects);
        assert_eq!(app.sidebar_project_idx, 1);
        assert_eq!(app.board_state.selected(), board, "the board stays");

        // Rooms: each column scrolls itself.
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        let buf = draw(&mut app, 150, 40);
        let (x, y) = find(&buf, "Tasks & Items").expect("rooms column");
        handle_mouse(&mut app, wheel(down, x, y + 3), &tx);
        assert_eq!(app.room_idx, 1, "wheel over Rooms moves the room cursor");
        assert_eq!(app.inspector_scroll, 0);
        handle_mouse(&mut app, wheel(MouseEventKind::ScrollUp, x, y + 3), &tx);
        assert_eq!(app.room_idx, 0);
        let buf = draw(&mut app, 150, 40);
        let (x, y) = find(&buf, "1m planning").expect("threads column");
        handle_mouse(&mut app, wheel(down, x, y + 3), &tx);
        assert_eq!(app.thread_state.selected(), Some(1), "wheel over Threads");
        assert_eq!(app.room_idx, 0);
        let buf = draw(&mut app, 150, 40);
        let (x, y) = find(&buf, "Loading messages").expect("messages column");
        handle_mouse(&mut app, wheel(MouseEventKind::ScrollUp, x, y + 2), &tx);
        assert_eq!(
            app.inspector_scroll, 3,
            "wheel over Messages scrolls the chat"
        );
        assert_eq!(app.thread_state.selected(), Some(1));
    }

    fn status(app: &TuiApp) -> String {
        app.status_banner
            .as_ref()
            .map(|(m, _)| m.clone())
            .unwrap_or_default()
    }

    #[test]
    fn capital_m_toggles_mouse_capture_and_says_so() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        assert!(app.mouse_capture, "captured by default");
        handle_key(&mut app, press(KeyCode::Char('M')), &tx);
        assert!(!app.mouse_capture);
        assert!(
            status(&app).contains("Mouse capture off"),
            "{}",
            status(&app)
        );
        handle_key(&mut app, press(KeyCode::Char('M')), &tx);
        assert!(app.mouse_capture);
        assert!(
            status(&app).contains("Mouse capture on"),
            "{}",
            status(&app)
        );

        let mut off = Vec::new();
        write_mouse_capture(&mut off, false).expect("disable");
        let off = String::from_utf8_lossy(&off);
        assert!(off.contains("\x1b[?1000l"), "{off:?}");
        let mut on = Vec::new();
        write_mouse_capture(&mut on, true).expect("enable");
        assert!(String::from_utf8_lossy(&on).contains("\x1b[?1000h"));

        // Typing M into the reply box is text.
        app.active_view = ActiveView::Rooms;
        app.inline_composer.focused = true;
        handle_key(&mut app, press(KeyCode::Char('M')), &tx);
        assert!(app.mouse_capture);
    }

    #[test]
    fn capital_y_copies_the_selection_through_osc_52() {
        use crate::tui::views::test_support::draw;
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('Y')), &tx);
        assert_eq!(
            app.clipboard.as_deref(),
            Some("#138 Build full 7-view Mission Control TUI")
        );
        assert!(status(&app).starts_with("Copied"), "{}", status(&app));

        handle_key(&mut app, press(KeyCode::Char('3')), &tx);
        handle_key(&mut app, press(KeyCode::Char('Y')), &tx);
        let q = app.clipboard.clone().unwrap_or_default();
        assert!(
            q.starts_with("Q71 Implement deterministic handles now?"),
            "{q:?}"
        );

        // Rooms: the message at the bottom of the chat (the newest one when not scrolled).
        handle_key(&mut app, press(KeyCode::Char('4')), &tx);
        let _ = draw(&mut app, 150, 40);
        handle_key(&mut app, press(KeyCode::Char('Y')), &tx);
        assert_eq!(
            app.clipboard.as_deref(),
            Some("Found it: @maya/agy-owl please take #143")
        );

        handle_key(&mut app, press(KeyCode::Char('1')), &tx);
        app.clipboard = None;
        handle_key(&mut app, press(KeyCode::Char('Y')), &tx);
        assert_eq!(app.clipboard, None);
        assert!(status(&app).contains("Nothing to copy"), "{}", status(&app));

        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
        assert_eq!(osc52("héllo!"), "\x1b]52;c;aMOpbGxvIQ==\x07");
        let mut out = Vec::new();
        write_clipboard(&mut out, "hi").expect("write");
        assert_eq!(out, b"\x1b]52;c;aGk=\x07");
    }

    fn reply_draft(app: &TuiApp) -> String {
        app.inline_composer.draft(REPLY_KEY).to_string()
    }

    #[test]
    fn at_mentions_autocomplete_in_the_reply_box() {
        let (mut app, tx, rx) = focused_reply_box();
        type_text(&mut app, "hi @cla", &tx);
        let popup = app.mention_popup().expect("popup open");
        assert_eq!(popup.candidates, vec!["maya/claude-owl".to_string()]);

        // Enter completes instead of sending.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert_eq!(reply_draft(&app), "hi @maya/claude-owl ");
        assert!(executed(drain(&rx)).is_empty(), "nothing sent");
        assert!(app.mention_popup().is_none(), "closed after completing");

        // ↑/↓ choose, Tab completes.
        type_text(&mut app, "and @ma", &tx);
        let popup = app.mention_popup().expect("popup open");
        assert_eq!(
            popup.candidates,
            vec!["maya", "maya/agy-owl", "maya/claude-owl"],
            "prefix matches, then alphabetical"
        );
        handle_key(&mut app, press(KeyCode::Down), &tx);
        handle_key(&mut app, press(KeyCode::Down), &tx);
        handle_key(&mut app, press(KeyCode::Up), &tx);
        assert_eq!(app.mention_popup().map(|p| p.selected), Some(1));
        assert_eq!(app.inspector_scroll, 0, "↑/↓ chose, didn't scroll the chat");
        handle_key(&mut app, press(KeyCode::Tab), &tx);
        assert_eq!(reply_draft(&app), "hi @maya/claude-owl and @maya/agy-owl ");

        // Esc closes the list, not the box; typing on keeps it closed for that mention.
        type_text(&mut app, "@ag", &tx);
        assert!(app.mention_popup().is_some());
        handle_key(&mut app, press(KeyCode::Esc), &tx);
        assert!(app.mention_popup().is_none());
        assert!(app.inline_composer.focused, "the reply box stays open");
        type_text(&mut app, "y", &tx);
        assert!(app.mention_popup().is_none(), "still dismissed");
        // With the list closed, Enter sends as usual.
        handle_key(&mut app, press(KeyCode::Enter), &tx);
        assert!(matches!(
            the_one_action(&rx),
            TuiAction::PostThreadMessage { .. }
        ));
    }

    #[test]
    fn help_and_server_switcher_scroll_by_line_and_page() {
        let (tx, _rx) = mpsc::channel();
        let mut app = crate::tui::views::test_support::app();
        handle_key(&mut app, press(KeyCode::Char('?')), &tx);
        handle_key(&mut app, press(KeyCode::Down), &tx);
        handle_key(&mut app, press(KeyCode::Char('j')), &tx);
        assert_eq!(app.overlay_scroll, 2);
        handle_key(&mut app, press(KeyCode::PageDown), &tx);
        assert!(app.overlay_scroll > 5, "a page: {}", app.overlay_scroll);
        handle_key(&mut app, press(KeyCode::PageUp), &tx);
        assert_eq!(app.overlay_scroll, 2);
        handle_key(&mut app, press(KeyCode::Up), &tx);
        assert_eq!(app.overlay_scroll, 1);
        handle_key(&mut app, press(KeyCode::Char('G')), &tx);
        assert_eq!(app.overlay_scroll, u16::MAX, "the renderer clamps it");
        handle_key(&mut app, press(KeyCode::Char('g')), &tx);
        assert_eq!(app.overlay_scroll, 0);
        assert_eq!(app.overlay, OverlayState::Help, "still open");
        handle_key(&mut app, press(KeyCode::Char('?')), &tx);
        assert_eq!(app.overlay, OverlayState::None);

        app.servers = (0..30).map(|_| app.servers[0].clone()).collect();
        handle_key(&mut app, press(KeyCode::Char('S')), &tx);
        handle_key(&mut app, press(KeyCode::PageDown), &tx);
        let OverlayState::ServerSwitcher { selected } = app.overlay else {
            panic!("switcher closed")
        };
        assert!(selected >= 5, "PgDn jumps a page: {selected}");
        handle_key(&mut app, press(KeyCode::End), &tx);
        assert_eq!(app.overlay, OverlayState::ServerSwitcher { selected: 29 });
        handle_key(&mut app, press(KeyCode::PageUp), &tx);
        handle_key(&mut app, press(KeyCode::Home), &tx);
        assert_eq!(app.overlay, OverlayState::ServerSwitcher { selected: 0 });
    }
}
