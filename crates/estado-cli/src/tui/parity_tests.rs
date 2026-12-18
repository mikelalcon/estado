//! #162: the web UI's actions in the TUI: confirm prompts, Rooms, Needs You, Board, `$EDITOR`,
//! Decisions and Party. Keys go through `handle_key`; results are the `EngineCmd`s sent and
//! the state / screen left behind.

use super::actions::TuiAction;
use super::engine::{EngineCmd, EngineEvent};
use super::state::{
    ActiveView, BoardSort, ComposerKind, EditorTarget, FocusZone, InboxTierTab, OverlayState,
    TuiApp,
};
use super::views::test_support::{AGENT_A, AGENT_B, HUMAN, NOW, app, draw, screen};
use super::{apply_engine_event, handle_key, handle_mouse};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use estado_core::domain::{
    ApprovalVerdict, EntityKind, PickHistoryEntry, QuestionState, SubscriptionState, TaskStatus,
    ThreadSubscription,
};
use estado_core::identity::{InboxItem, InboxTier};
use estado_core::ids::{PrincipalId, ProjectId, QuestionId, RoomId, ThreadId};
use std::sync::mpsc::{self, Receiver, Sender};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut TuiApp, code: KeyCode, tx: &Sender<EngineCmd>) {
    handle_key(app, key(code), tx);
}

fn ctrl(app: &mut TuiApp, c: char, tx: &Sender<EngineCmd>) {
    handle_key(
        app,
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
        tx,
    );
}

fn type_text(app: &mut TuiApp, text: &str, tx: &Sender<EngineCmd>) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch), tx);
    }
}

fn drain(rx: &Receiver<EngineCmd>) -> Vec<EngineCmd> {
    rx.try_iter().collect()
}

fn executed(rx: &Receiver<EngineCmd>) -> Vec<TuiAction> {
    drain(rx)
        .into_iter()
        .filter_map(|c| match c {
            EngineCmd::ExecuteAction(a) => Some(a),
            _ => None,
        })
        .collect()
}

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

fn status(app: &TuiApp) -> String {
    app.status_banner
        .as_ref()
        .map(|(m, _)| m.clone())
        .unwrap_or_default()
}

fn confirm_action(app: &TuiApp) -> Option<TuiAction> {
    match &app.overlay {
        OverlayState::Confirm { action, .. } => Some((**action).clone()),
        _ => None,
    }
}

fn composer_kind(app: &TuiApp) -> Option<ComposerKind> {
    match &app.overlay {
        OverlayState::Composer { kind, .. } => Some(kind.clone()),
        _ => None,
    }
}

fn composer_text(app: &TuiApp) -> (String, String) {
    match &app.overlay {
        OverlayState::Composer { input, form, .. } => (
            input.as_str().to_string(),
            form.as_ref()
                .map(|f| f.body.as_str().to_string())
                .unwrap_or_default(),
        ),
        other => panic!("no composer: {other:?}"),
    }
}

fn select_task(app: &mut TuiApp, task_id: &str) {
    let snap = app.snapshot.clone().expect("snapshot");
    let row = app
        .board_rows()
        .iter()
        .position(|r| {
            matches!(r, super::state::BoardRow::TaskRow { task_idx, .. }
                if snap.tasks[*task_idx].id.0 == task_id)
        })
        .expect("task row");
    app.board_state.select(Some(row));
}

/// Fixture plus `#random` (one thread), so Rooms has an archivable room.
fn rooms_app() -> TuiApp {
    let mut app = app();
    let mut snap = app.snapshot.clone().expect("snapshot");
    let mut room = snap.rooms[0].clone();
    room.id = RoomId("rm_random".into());
    room.slug = "random".into();
    room.name = "Random".into();
    snap.rooms.push(room);
    let mut th = snap.threads[0].clone();
    th.id = ThreadId("thr_random".into());
    th.room_id = Some(RoomId("rm_random".into()));
    th.title = "random chatter".into();
    snap.threads.push(th);
    app.apply_snapshot(snap);
    app
}

// -- 1. Confirm prompts --------------------------------------------------------------------

#[test]
fn d_on_the_board_asks_before_marking_the_task_done() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    select_task(&mut app, "tsk_140");
    press(&mut app, KeyCode::Char('d'), &tx);
    assert_eq!(
        confirm_action(&app),
        Some(TuiAction::CompleteTask {
            task_id: "tsk_140".into(),
            msg: None,
        })
    );
    assert!(executed(&rx).is_empty(), "nothing sent before the confirm");

    press(&mut app, KeyCode::Char('n'), &tx);
    assert_eq!(app.overlay, OverlayState::None, "n cancels");
    press(&mut app, KeyCode::Char('d'), &tx);
    press(&mut app, KeyCode::Esc, &tx);
    assert_eq!(app.overlay, OverlayState::None, "Esc cancels");
    assert!(executed(&rx).is_empty());

    press(&mut app, KeyCode::Char('d'), &tx);
    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(app.overlay, OverlayState::None);
    let sent = executed(&rx);
    assert!(
        matches!(sent.as_slice(), [TuiAction::CompleteTask { task_id, .. }] if task_id == "tsk_140"),
        "{sent:?}"
    );

    press(&mut app, KeyCode::Char('d'), &tx);
    press(&mut app, KeyCode::Enter, &tx);
    assert_eq!(executed(&rx).len(), 1, "Enter confirms too");
}

#[test]
fn confirm_prompt_shows_what_happens_and_its_keys() {
    let (tx, _rx) = mpsc::channel();
    let mut app = app();
    select_task(&mut app, "tsk_140");
    press(&mut app, KeyCode::Char('D'), &tx);
    let s = screen(&draw(&mut app, 140, 40));
    for needle in [
        "Delete #140?",
        "Interactive TUI actions",
        "Enter / y delete",
        "Esc / n cancel",
    ] {
        assert!(s.contains(needle), "missing {needle}:\n{s}");
    }
}

/// A confirm that came from a composer goes back to it, text intact, on Esc / n / a click
/// outside.
#[test]
fn cancelling_a_confirm_returns_to_its_composer() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    select_task(&mut app, "tsk_139");
    press(&mut app, KeyCode::Char('X'), &tx);
    type_text(&mut app, "duplicate of #138", &tx);
    press(&mut app, KeyCode::Enter, &tx);
    assert!(confirm_action(&app).is_some());
    press(&mut app, KeyCode::Char('n'), &tx);
    assert_eq!(composer_text(&app).0, "duplicate of #138");

    press(&mut app, KeyCode::Enter, &tx);
    draw(&mut app, 140, 40);
    handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &tx,
    );
    assert_eq!(composer_text(&app).0, "duplicate of #138");
    assert!(executed(&rx).is_empty());
}

// -- 2. Rooms --------------------------------------------------------------------------------

#[test]
fn shift_x_archives_the_selected_room_after_a_confirm() {
    let (tx, rx) = mpsc::channel();
    let mut app = rooms_app();
    press(&mut app, KeyCode::Char('4'), &tx);
    press(&mut app, KeyCode::Left, &tx);
    assert_eq!(app.focus, FocusZone::RoomsList);

    // #general always stays, like the web.
    press(&mut app, KeyCode::Char('X'), &tx);
    assert_eq!(app.overlay, OverlayState::None);
    assert!(status(&app).contains("#general"), "{}", status(&app));

    press(&mut app, KeyCode::Down, &tx);
    press(&mut app, KeyCode::Char('X'), &tx);
    assert_eq!(
        confirm_action(&app),
        Some(TuiAction::ArchiveRoom {
            room_id: "rm_random".into(),
            slug: "random".into(),
        })
    );
    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(executed(&rx).len(), 1);

    // The virtual Tasks & Items room isn't a room.
    press(&mut app, KeyCode::Down, &tx);
    press(&mut app, KeyCode::Char('X'), &tx);
    assert_eq!(app.overlay, OverlayState::None);
    assert!(status(&app).contains("Tasks & Items"), "{}", status(&app));
}

#[test]
fn shift_x_on_a_thread_deletes_it_after_a_confirm() {
    let (tx, rx) = mpsc::channel();
    let mut app = rooms_app();
    press(&mut app, KeyCode::Char('4'), &tx);
    assert_eq!(app.focus, FocusZone::MainList);
    press(&mut app, KeyCode::Char('X'), &tx);
    assert_eq!(
        confirm_action(&app),
        Some(TuiAction::DeleteThread {
            thread_id: "thr_planning".into(),
            title: "planning".into(),
        })
    );
    press(&mut app, KeyCode::Enter, &tx);
    assert_eq!(executed(&rx).len(), 1);
}

#[test]
fn m_mutes_or_unmutes_my_subscription_to_the_open_thread() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('4'), &tx);
    drain(&rx);
    // Not subscribed (only @agy-owl is): m subscribes, as the web's toggle does.
    press(&mut app, KeyCode::Char('m'), &tx);
    assert_eq!(
        executed(&rx),
        vec![TuiAction::SetThreadSubscription {
            thread_id: "thr_planning".into(),
            muted: false,
        }]
    );

    let mine = |state| ThreadSubscription {
        thread_id: ThreadId("thr_planning".into()),
        principal_id: PrincipalId(HUMAN.into()),
        state,
        reason: "member".into(),
        last_read_message_id: None,
        last_read_seq: 0,
        created_at_ms: NOW,
        updated_at_ms: NOW,
    };
    for (state, muted) in [
        (SubscriptionState::Subscribed, true),
        (SubscriptionState::Muted, false),
    ] {
        let messages = app.active_thread_messages.clone();
        apply_engine_event(
            &mut app,
            EngineEvent::ThreadLoaded {
                thread_id: "thr_planning".into(),
                messages,
                subscriptions: vec![mine(state)],
            },
            &tx,
        );
        drain(&rx);
        press(&mut app, KeyCode::Char('m'), &tx);
        assert_eq!(
            executed(&rx),
            vec![TuiAction::SetThreadSubscription {
                thread_id: "thr_planning".into(),
                muted,
            }],
            "{state:?}"
        );
    }
}

#[test]
fn o_on_a_mention_opens_its_thread_in_rooms() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    app.active_thread_id = None;
    press(&mut app, KeyCode::Char('3'), &tx);
    press(&mut app, KeyCode::Tab, &tx);
    assert_eq!(app.inbox_tier, InboxTierTab::Mentions);
    drain(&rx);
    press(&mut app, KeyCode::Char('o'), &tx);
    assert_eq!(app.active_view, ActiveView::Rooms);
    assert_eq!(
        app.selected_thread().map(|t| t.id.0.as_str()),
        Some("thr_planning")
    );
    assert_eq!(app.focus, FocusZone::MainSecondary, "Messages focused");
    assert!(
        drain(&rx).iter().any(
            |c| matches!(c, EngineCmd::LoadThread { thread_id } if thread_id == "thr_planning")
        ),
        "the thread is loaded"
    );

    // Enter on a Ready & FYI item's details does the same. (Opening the thread above read
    // its reply, so start over.)
    let mut app = super::views::test_support::app();
    press(&mut app, KeyCode::Char('3'), &tx);
    app.inbox_tier = InboxTierTab::ReadyFyi;
    app.clamp_all_selections();
    app.focus = FocusZone::MainSecondary;
    press(&mut app, KeyCode::Enter, &tx);
    assert_eq!(app.active_view, ActiveView::Rooms);

    // Background patrol digests aren't in a thread.
    press(&mut app, KeyCode::Char('3'), &tx);
    app.inbox_tier = InboxTierTab::Background;
    app.clamp_all_selections();
    press(&mut app, KeyCode::Char('o'), &tx);
    assert_eq!(app.active_view, ActiveView::Inbox);
    assert!(
        status(&app).contains("isn't in a thread"),
        "{}",
        status(&app)
    );
}

// -- 3. Needs You ----------------------------------------------------------------------------

#[test]
fn shift_c_acks_every_item_of_the_category_after_a_confirm() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('3'), &tx);
    press(&mut app, KeyCode::Char('C'), &tx);
    assert_eq!(
        app.overlay,
        OverlayState::None,
        "not for Blocking questions"
    );
    press(&mut app, KeyCode::Tab, &tx);
    press(&mut app, KeyCode::Char('C'), &tx);
    assert_eq!(
        confirm_action(&app),
        Some(TuiAction::AckInboxItems {
            item_ids: vec!["ibx_1".into()],
            label: "Mentions".into(),
        })
    );
    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(executed(&rx).len(), 1);
}

#[test]
fn shift_r_retires_the_question_with_a_reason_and_a_confirm() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('3'), &tx);
    press(&mut app, KeyCode::Char('R'), &tx);
    assert!(matches!(
        composer_kind(&app),
        Some(ComposerKind::RetireQuestion { ref question_id, .. }) if question_id == "qst_71"
    ));
    press(&mut app, KeyCode::Enter, &tx);
    assert!(
        matches!(app.overlay, OverlayState::Composer { .. }),
        "a reason is required"
    );
    type_text(&mut app, "superseded by Q72", &tx);
    press(&mut app, KeyCode::Enter, &tx);
    let want = TuiAction::RetireQuestion {
        question_id: "qst_71".into(),
        code: "Q71".into(),
        reason: "superseded by Q72".into(),
    };
    assert_eq!(confirm_action(&app), Some(want.clone()));
    let s = screen(&draw(&mut app, 140, 40));
    assert!(s.contains("Retire Q71?"), "{s}");
    assert!(s.contains("Reason: superseded by Q72"), "{s}");

    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(executed(&rx), vec![want.clone()]);
    assert!(
        matches!(
            app.overlay,
            OverlayState::Composer {
                pending: Some(_),
                ..
            }
        ),
        "the reason stays up while sending"
    );
    succeed(&mut app, &want, &tx);
    assert_eq!(app.overlay, OverlayState::None);
}

fn pick(text: &str, sure: u8, at: i64) -> PickHistoryEntry {
    PickHistoryEntry {
        id: format!("pk_{sure}"),
        project_id: ProjectId("prj_estado".into()),
        question_id: QuestionId("qst_71".into()),
        principal_id: Some(PrincipalId(AGENT_A.into())),
        pick_text: text.into(),
        sure_pct: sure,
        rationale: Some("ghosts pile up".into()),
        created_at_ms: at,
    }
}

#[test]
fn the_question_shows_its_options_and_pick_history() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('3'), &tx);
    let loads: Vec<String> = drain(&rx)
        .into_iter()
        .filter_map(|c| match c {
            EngineCmd::LoadPickHistory { question_id } => Some(question_id),
            _ => None,
        })
        .collect();
    assert_eq!(loads, vec!["qst_71"]);
    // Once per question version.
    press(&mut app, KeyCode::Char('j'), &tx);
    press(&mut app, KeyCode::Char('k'), &tx);
    assert!(
        !drain(&rx)
            .iter()
            .any(|c| matches!(c, EngineCmd::LoadPickHistory { .. }))
    );

    apply_engine_event(
        &mut app,
        EngineEvent::PickHistoryLoaded {
            question_id: "qst_71".into(),
            entries: vec![
                pick("Later", 40, NOW - 300_000),
                pick("Yes: reclaim by session id", 80, NOW - 60_000),
            ],
        },
        &tx,
    );
    app.focus = FocusZone::MainSecondary;
    let s = screen(&draw(&mut app, 170, 60));
    for needle in ["OPTIONS", "Yes now", "PICK HISTORY (2)", "40%", "Later"] {
        assert!(s.contains(needle), "missing {needle}:\n{s}");
    }
}

fn gate_item() -> InboxItem {
    let mut item = app().snapshot.expect("snapshot").inbox.blocking[0].clone();
    item.id = "ibx_gate".into();
    item.tier = InboxTier::Blocking;
    item.kind = "approval.requested".into();
    item.thread_id = None;
    item.entity_kind = Some(EntityKind::Task);
    item.entity_id = Some("tsk_140".into());
    item.payload = serde_json::json!({ "code": "140", "title": "Ship the TUI actions" });
    item
}

#[test]
fn v_lists_approvals_and_signs_off_a_gate_through_confirm_and_step_up() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    let mut snap = app.snapshot.clone().expect("snapshot");
    snap.inbox.blocking.push(gate_item());
    app.apply_snapshot(snap);

    press(&mut app, KeyCode::Char('V'), &tx);
    assert_eq!(app.overlay, OverlayState::Approvals { selected: 0 });
    let s = screen(&draw(&mut app, 140, 40));
    for needle in [
        "Approvals · 2",
        "#140",
        "Ship the TUI actions",
        "@maya/agy-owl",
        "Run cargo install",
        "a approve",
    ] {
        assert!(s.contains(needle), "missing {needle}:\n{s}");
    }

    press(&mut app, KeyCode::Char('a'), &tx);
    let want = TuiAction::RecordApproval {
        entity_kind: EntityKind::Task,
        entity_id: "tsk_140".into(),
        label: "#140".into(),
        verdict: ApprovalVerdict::Approved,
        inbox_item_id: Some("ibx_gate".into()),
    };
    assert_eq!(confirm_action(&app), Some(want.clone()));
    assert!(want.requires_human_step_up(), "sign-off is human-only");
    press(&mut app, KeyCode::Esc, &tx);
    assert_eq!(app.overlay, OverlayState::Approvals { selected: 0 });
    press(&mut app, KeyCode::Char('x'), &tx);
    press(&mut app, KeyCode::Char('y'), &tx);
    assert!(matches!(
        executed(&rx).as_slice(),
        [TuiAction::RecordApproval {
            verdict: ApprovalVerdict::Rejected,
            ..
        }]
    ));

    // The waiting agent's prompt is answered in its terminal: a only explains that.
    press(&mut app, KeyCode::Char('V'), &tx);
    press(&mut app, KeyCode::Char('j'), &tx);
    press(&mut app, KeyCode::Char('a'), &tx);
    assert_eq!(app.overlay, OverlayState::Approvals { selected: 1 });
    assert!(status(&app).contains("terminal"), "{}", status(&app));
    assert!(executed(&rx).is_empty());
}

// -- 4. Board --------------------------------------------------------------------------------

fn board_codes(app: &TuiApp) -> Vec<String> {
    let snap = app.snapshot.as_ref().expect("snapshot");
    app.board_rows()
        .iter()
        .filter_map(|r| match r {
            super::state::BoardRow::TaskRow { task_idx, .. } => {
                Some(snap.tasks[*task_idx].code.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn f_filters_the_board_and_shows_the_filter_in_its_border() {
    let (tx, _rx) = mpsc::channel();
    let mut app = app();
    assert_eq!(board_codes(&app), vec!["138", "138.1", "140", "139"]);
    for (query, want) in [
        ("stalled", vec!["140"]),
        ("p2", vec!["139"]),
        ("@claude", vec!["138"]),
        ("quick", vec!["139"]),
        ("split", vec!["138.1"]),
    ] {
        press(&mut app, KeyCode::Char('f'), &tx);
        ctrl(&mut app, 'u', &tx);
        type_text(&mut app, query, &tx);
        press(&mut app, KeyCode::Enter, &tx);
        assert_eq!(board_codes(&app), want, "{query}");
    }
    let s = screen(&draw(&mut app, 170, 46));
    assert!(s.contains("⧩ split"), "{s}");

    press(&mut app, KeyCode::Char('f'), &tx);
    ctrl(&mut app, 'u', &tx);
    press(&mut app, KeyCode::Enter, &tx);
    assert_eq!(app.board_filter, None, "empty clears");
    assert_eq!(board_codes(&app).len(), 4);
}

#[test]
fn o_cycles_the_board_sort_and_keeps_the_selection() {
    let (tx, _rx) = mpsc::channel();
    let mut app = app();
    let mut snap = app.snapshot.clone().expect("snapshot");
    // #140 was touched last.
    snap.tasks
        .iter_mut()
        .find(|t| t.id.0 == "tsk_140")
        .expect("task")
        .updated_at_ms = NOW - 1_000;
    app.apply_snapshot(snap);
    select_task(&mut app, "tsk_138");

    press(&mut app, KeyCode::Char('o'), &tx);
    assert_eq!(app.board_sort, BoardSort::Updated);
    assert_eq!(board_codes(&app), vec!["140", "138", "138.1", "139"]);
    assert_eq!(app.selected_task().map(|t| t.code.as_str()), Some("138"));
    let s = screen(&draw(&mut app, 170, 46));
    assert!(s.contains("↕updated"), "{s}");

    press(&mut app, KeyCode::Char('o'), &tx);
    assert_eq!(app.board_sort, BoardSort::Number);
    press(&mut app, KeyCode::Char('o'), &tx);
    assert_eq!(app.board_sort, BoardSort::Priority);
}

#[test]
fn n_creates_a_task_with_a_body_and_an_epic() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('n'), &tx);
    type_text(&mut app, "Ship parity", &tx);
    press(&mut app, KeyCode::Down, &tx);
    type_text(&mut app, "line one", &tx);
    press(&mut app, KeyCode::Enter, &tx);
    type_text(&mut app, "line two", &tx);
    ctrl(&mut app, 't', &tx);
    let s = screen(&draw(&mut app, 140, 40));
    assert!(s.contains("File under E8 Multi-Server"), "{s}");
    assert!(s.contains("Body"), "{s}");
    press(&mut app, KeyCode::Up, &tx);
    press(&mut app, KeyCode::Up, &tx);
    press(&mut app, KeyCode::Enter, &tx);
    assert_eq!(
        executed(&rx),
        vec![TuiAction::CreateTask {
            title: "Ship parity".into(),
            priority: 2,
            description: "line one\nline two".into(),
            epic_id: Some("epc_8".into()),
            milestone_id: None,
        }]
    );
}

#[test]
fn e_edits_the_tasks_title_and_body() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    select_task(&mut app, "tsk_139");
    press(&mut app, KeyCode::Char('e'), &tx);
    assert_eq!(
        composer_text(&app),
        (
            "Quick jump and help overlay".to_string(),
            "Full description of Quick jump and help overlay".to_string()
        )
    );
    type_text(&mut app, "!", &tx);
    press(&mut app, KeyCode::Down, &tx);
    type_text(&mut app, " (v2)", &tx);
    ctrl(&mut app, 's', &tx);
    assert_eq!(
        executed(&rx),
        vec![TuiAction::UpdateTask {
            task_id: "tsk_139".into(),
            code: "139".into(),
            title: "Quick jump and help overlay!".into(),
            description: "Full description of Quick jump and help overlay (v2)".into(),
            priority: None,
        }]
    );
}

#[test]
fn shift_n_adds_a_subtask_to_the_selected_task() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    select_task(&mut app, "tsk_139");
    press(&mut app, KeyCode::Char('N'), &tx);
    type_text(&mut app, "Write the help rows", &tx);
    press(&mut app, KeyCode::Enter, &tx);
    assert_eq!(
        executed(&rx),
        vec![TuiAction::CreateSubtask {
            parent_id: "tsk_139".into(),
            title: "Write the help rows".into(),
            priority: 2,
            description: String::new(),
        }]
    );
}

#[test]
fn shift_x_cancels_and_shift_d_deletes_a_task_after_a_confirm() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    select_task(&mut app, "tsk_139");
    press(&mut app, KeyCode::Char('X'), &tx);
    type_text(&mut app, "duplicate", &tx);
    press(&mut app, KeyCode::Enter, &tx);
    let cancel = TuiAction::TransitionTask {
        task_id: "tsk_139".into(),
        status: TaskStatus::Cancelled,
        reason: Some("duplicate".into()),
    };
    assert_eq!(confirm_action(&app), Some(cancel.clone()));
    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(executed(&rx), vec![cancel.clone()]);
    succeed(&mut app, &cancel, &tx);

    press(&mut app, KeyCode::Char('D'), &tx);
    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(
        executed(&rx),
        vec![TuiAction::DeleteTask {
            task_id: "tsk_139".into(),
            code: "139".into(),
        }]
    );
}

// -- 5. $VISUAL / $EDITOR --------------------------------------------------------------------

#[test]
fn ctrl_g_hands_the_reply_draft_to_the_editor_and_loads_it_back_unsent() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('4'), &tx);
    press(&mut app, KeyCode::Char('c'), &tx);
    type_text(&mut app, "hello", &tx);
    drain(&rx);
    ctrl(&mut app, 'g', &tx);
    let target = EditorTarget::Reply {
        draft_key: "thread:thr_planning".into(),
    };
    assert_eq!(app.editor_request, Some(target.clone()));
    assert_eq!(super::editor_text(&app, &target).as_deref(), Some("hello"));
    super::apply_editor_text(&mut app, &target, "hello\nfrom the editor\n".into());
    assert_eq!(
        app.inline_composer.draft("thread:thr_planning"),
        "hello\nfrom the editor"
    );
    assert!(app.inline_composer.multiline, "a multi-line draft");
    assert!(executed(&rx).is_empty(), "never sent");
}

#[test]
fn ctrl_g_in_a_composer_edits_the_focused_field() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('n'), &tx);
    type_text(&mut app, "Title", &tx);
    ctrl(&mut app, 'g', &tx);
    assert_eq!(app.editor_request, Some(EditorTarget::Composer));
    // Titles are one line.
    super::apply_editor_text(&mut app, &EditorTarget::Composer, "New\ntitle\n".into());
    assert_eq!(composer_text(&app).0, "New title");
    press(&mut app, KeyCode::Down, &tx);
    super::apply_editor_text(&mut app, &EditorTarget::Composer, "a\nbody\n".into());
    assert_eq!(composer_text(&app).1, "a\nbody");
    assert!(executed(&rx).is_empty());
}

/// The editor runs with the terminal back to normal: bracketed paste, mouse and the alternate
/// screen off, raw mode off; all of it comes back afterwards, mouse capture as it was.
#[test]
fn the_editor_runs_outside_the_tuis_terminal_modes() {
    use std::cell::RefCell;
    let raw = RefCell::new(Vec::new());
    let mut out = Vec::new();
    let got = super::suspended(&mut out, false, &mut |on| raw.borrow_mut().push(on), || {
        assert_eq!(*raw.borrow(), vec![false], "raw mode is off while it runs");
        7
    });
    assert_eq!(got, 7);
    assert_eq!(*raw.borrow(), vec![false, true], "raw mode back on after");
    let out = String::from_utf8_lossy(&out);
    let at = |seq: &str| {
        out.find(seq)
            .unwrap_or_else(|| panic!("{seq:?} missing: {out:?}"))
    };
    let last = |seq: &str| {
        out.rfind(seq)
            .unwrap_or_else(|| panic!("{seq:?} missing: {out:?}"))
    };
    assert!(
        at("\x1b[?2004l") < at("\x1b[?2004h"),
        "bracketed paste off, then on"
    );
    assert!(
        at("\x1b[?1049l") < at("\x1b[?1049h"),
        "main screen, then alternate"
    );
    assert!(
        at("\x1b[?1000l") < at("\x1b[?1000h"),
        "mouse released for the editor"
    );
    assert!(
        last("\x1b[?1000l") > last("\x1b[?1000h"),
        "mouse capture stays off as the user had it (M)"
    );
}

// -- 6. Decisions & Party --------------------------------------------------------------------

#[test]
fn decisions_n_records_one_and_s_supersedes_after_a_confirm() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('5'), &tx);
    press(&mut app, KeyCode::Char('n'), &tx);
    type_text(&mut app, "Use SSE", &tx);
    press(&mut app, KeyCode::Enter, &tx);
    assert_eq!(
        executed(&rx),
        vec![TuiAction::CreateDecision {
            title: "Use SSE".into(),
            body: String::new(),
            supersedes: None,
        }]
    );
    app.overlay = OverlayState::None;

    press(&mut app, KeyCode::Char('s'), &tx);
    assert_eq!(
        composer_text(&app).0,
        "Build deterministic reconnect handles"
    );
    type_text(&mut app, " v2", &tx);
    press(&mut app, KeyCode::Enter, &tx);
    let want = TuiAction::CreateDecision {
        title: "Build deterministic reconnect handles v2".into(),
        body: "Approved in planning thread".into(),
        supersedes: Some("dec_44".into()),
    };
    assert_eq!(confirm_action(&app), Some(want.clone()));
    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(executed(&rx), vec![want]);
}

#[test]
fn party_o_opens_the_agents_task_c_messages_it_and_x_removes_it() {
    let (tx, rx) = mpsc::channel();
    let mut app = app();
    press(&mut app, KeyCode::Char('7'), &tx);
    press(&mut app, KeyCode::Char('c'), &tx);
    assert!(
        matches!(
            composer_kind(&app),
            Some(ComposerKind::EntityReply { ref entity_id, .. }) if entity_id == "tsk_138"
        ),
        "{:?}",
        app.overlay
    );
    assert_eq!(composer_text(&app).0, "@maya/claude-owl ");
    press(&mut app, KeyCode::Esc, &tx);

    press(&mut app, KeyCode::Char('o'), &tx);
    assert_eq!(app.active_view, ActiveView::Board);
    assert_eq!(
        app.selected_task().map(|t| t.id.0.as_str()),
        Some("tsk_138")
    );

    press(&mut app, KeyCode::Char('7'), &tx);
    press(&mut app, KeyCode::Char('j'), &tx);
    press(&mut app, KeyCode::Char('X'), &tx);
    let want = TuiAction::RemoveAgent {
        principal_id: AGENT_B.into(),
        handle: "maya/agy-owl".into(),
    };
    assert_eq!(confirm_action(&app), Some(want.clone()));
    assert!(want.requires_human_step_up());
    drain(&rx);
    press(&mut app, KeyCode::Char('y'), &tx);
    assert_eq!(executed(&rx), vec![want]);
}

// -- Footer & help ---------------------------------------------------------------------------

#[test]
fn footer_and_help_list_the_new_keys() {
    let (tx, _rx) = mpsc::channel();
    let mut app = app();
    let s = screen(&draw(&mut app, 220, 46));
    for needle in ["f filter", "o sort", "X cancel"] {
        assert!(s.contains(needle), "Board footer missing {needle}:\n{s}");
    }
    press(&mut app, KeyCode::Char('3'), &tx);
    let s = screen(&draw(&mut app, 220, 46));
    for needle in ["R retire", "V approvals"] {
        assert!(
            s.contains(needle),
            "Needs You footer missing {needle}:\n{s}"
        );
    }
    press(&mut app, KeyCode::Char('?'), &tx);
    let s = screen(&draw(&mut app, 200, 120));
    for needle in [
        "archive room / delete thread",
        "mute / unmute thread",
        "ack all in the category",
        "retire question",
        "approvals",
        "edit in $VISUAL / $EDITOR",
        "filter (status @who p1 text)",
    ] {
        assert!(s.contains(needle), "help missing {needle}:\n{s}");
    }
    // Both columns fit a 44-row terminal without scrolling.
    let s = screen(&draw(&mut app, 140, 44));
    for needle in ["remove agent (human, confirm)", "never written to disk"] {
        assert!(
            s.contains(needle),
            "help cut off at 44 rows, {needle}:\n{s}"
        );
    }
    assert!(!s.contains("PgUp/PgDn scroll"), "no scrolling needed:\n{s}");
    let _ = QuestionState::Open;
}

/// The confirm box is as tall as its text (popups are at least 5 rows, so a 2-line prompt
/// keeps one empty row).
#[test]
fn confirm_prompt_has_no_spare_rows() {
    let (tx, _rx) = mpsc::channel();
    let mut app = app();
    select_task(&mut app, "tsk_140");
    press(&mut app, KeyCode::Char('D'), &tx);
    let buf = draw(&mut app, 140, 40);
    let s = screen(&buf);
    let lines: Vec<&str> = s.lines().collect();
    let last_text = lines
        .iter()
        .position(|l| l.contains("leaves the Board"))
        .expect("prompt body");
    assert!(
        lines[last_text + 1..=last_text + 2]
            .iter()
            .any(|l| l.contains("Enter / y delete")),
        "bottom border right under the text:\n{s}"
    );
}
