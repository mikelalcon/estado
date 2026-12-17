//! Backend-agnostic conformance test suite for any `Storage` implementation
//! (SQLite now, Postgres later).

use super::*;
use crate::domain::CodeMode;
use crate::error::StorageError;
use std::sync::{Arc, Barrier};
use std::thread;

fn seed_actor_and_project(store: &dyn Storage) -> (ActorContext, Principal, Project) {
    let owner = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Human,
            handle: "maya".into(),
            display_name: "Maya".into(),
            owner_principal_id: None,
            color: Some("emerald".into()),
        })
        .expect("ensure owner principal");
    let actor = ActorContext::human(owner.id.clone());
    let project = store
        .create_project(
            &actor,
            CreateProjectInput {
                slug: format!("proj-{}", ulid::Ulid::new().to_string().to_lowercase()),
                name: "Test Project".into(),
                description: "Conformance project".into(),
                root_path: None,
                git_remote: None,
                code_mode: CodeMode::LocalGit,
                inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            },
        )
        .expect("create project");
    (actor, owner, project)
}

/// Run the full behavioral conformance suite against a fresh `Storage` instance.
pub fn run_all(store: Arc<dyn Storage>, backup_dest: &Path) {
    test_project_seed_and_optimistic_lock(store.as_ref());
    test_hierarchy_closing_guard_and_pct_cap(store.as_ref());
    test_dag_dependencies_and_cycle_rejection(store.as_ref());
    test_atomic_lease_race_renew_release_and_pause(Arc::clone(&store));
    test_capsules_and_checkpoints(store.as_ref());
    test_collab_questions_decisions_rooms_threads_and_promote(store.as_ref());
    test_events_subscribe_backfill_and_tail(Arc::clone(&store));
    test_fts_search_and_soft_delete(store.as_ref());
    test_backup_and_snapshot_roundtrip(store.as_ref(), backup_dest);
}

fn test_project_seed_and_optimistic_lock(store: &dyn Storage) {
    let (actor, _, project) = seed_actor_and_project(store);
    let rooms = store.list_rooms(&project.id).unwrap();
    assert!(
        rooms
            .iter()
            .any(|r| r.slug == "general" && r.coordinator_watch),
        "project creation must seed #general room with coordinator_watch=true"
    );
    assert_eq!(store.latest_seq(&project.id).unwrap(), 1);

    let updated = store
        .update_project(
            &actor,
            &project.id,
            UpdateProjectPatch {
                name: Some("Renamed".into()),
                ..Default::default()
            },
            project.version,
        )
        .unwrap();
    assert_eq!(updated.name, "Renamed");
    assert_eq!(updated.version, project.version + 1);

    // Stale expected_version must fail with VersionConflict
    let err = store
        .update_project(
            &actor,
            &project.id,
            UpdateProjectPatch {
                name: Some("Stale".into()),
                ..Default::default()
            },
            project.version,
        )
        .unwrap_err();
    assert!(
        matches!(err, StorageError::VersionConflict { .. }),
        "{err:?}"
    );
}

fn test_hierarchy_closing_guard_and_pct_cap(store: &dyn Storage) {
    let (actor, _, project) = seed_actor_and_project(store);

    let ms = store
        .create_milestone(
            &actor,
            CreateMilestoneInput {
                project_id: project.id.clone(),
                slug: "v2-alpha".into(),
                title: "v2 Alpha".into(),
                description: String::new(),
                target_date: Some("2027-01-15".into()),
            },
        )
        .unwrap();
    assert_eq!(ms.code(), "MS1");

    let epic = store
        .create_epic(
            &actor,
            CreateEpicInput {
                project_id: project.id.clone(),
                milestone_id: Some(ms.id.clone()),
                title: "SQLite Storage".into(),
                outcome: "Fast local & server persistence".into(),
                description: String::new(),
                priority: 1,
            },
        )
        .unwrap();
    assert_eq!(epic.code(), "E1");

    let parent = store
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: project.id.clone(),
                epic_id: Some(epic.id.clone()),
                milestone_id: None,
                title: "Build SQLite backend".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::L,
                area_tags: vec!["storage".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();
    assert_eq!(parent.code, "1");
    assert_eq!(parent.pct, 0);

    let sub = store
        .create_subtask(
            &actor,
            CreateSubtaskInput {
                project_id: project.id.clone(),
                parent_task_id: parent.id.clone(),
                title: "Write DDL".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();
    assert_eq!(sub.code, "1.1");

    // 3rd level subtask must be rejected
    let err = store
        .create_subtask(
            &actor,
            CreateSubtaskInput {
                project_id: project.id.clone(),
                parent_task_id: sub.id.clone(),
                title: "Too deep".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::S,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap_err();
    assert!(matches!(err, StorageError::Validation(_)), "{err:?}");

    // Strict <= 99% cap on progress while not Done
    let started = store
        .transition_task(&actor, &sub.id, TaskTransition::Start, None)
        .unwrap();
    assert_eq!(started.status, TaskStatus::InProgress);
    let prog = store
        .transition_task(
            &actor,
            &sub.id,
            TaskTransition::Progress {
                pct: 100,
                msg: "almost".into(),
            },
            None,
        )
        .unwrap();
    assert_eq!(prog.pct, 99, "open task must clamp progress to <= 99%");

    // Closing guard: completing parent with open subtask must fail without force
    let err = store
        .complete_task(&actor, &parent.id, None, false)
        .unwrap_err();
    assert!(
        matches!(err, StorageError::UnfinishedChildren(_)),
        "expected UnfinishedChildren, got {err:?}"
    );

    // Completing subtask -> 100%, then completing parent -> 100%
    let done_sub = store
        .complete_task(&actor, &sub.id, Some("done".into()), false)
        .unwrap();
    assert_eq!(done_sub.status, TaskStatus::Done);
    assert_eq!(done_sub.pct, 100);

    let done_parent = store
        .complete_task(&actor, &parent.id, Some("all done".into()), false)
        .unwrap();
    assert_eq!(done_parent.status, TaskStatus::Done);
    assert_eq!(done_parent.pct, 100);

    // Completing epic and milestone succeeds once children are done
    let done_epic = store.complete_epic(&actor, &epic.id, false).unwrap();
    assert_eq!(done_epic.status, EpicStatus::Done);
    let done_ms = store.complete_milestone(&actor, &ms.id, false).unwrap();
    assert_eq!(done_ms.status, MilestoneStatus::Done);
}

fn test_dag_dependencies_and_cycle_rejection(store: &dyn Storage) {
    let (actor, _, project) = seed_actor_and_project(store);
    let mk = |title: &str| {
        store
            .create_task(
                &actor,
                CreateTaskInput {
                    project_id: project.id.clone(),
                    epic_id: None,
                    milestone_id: None,
                    title: title.into(),
                    description: String::new(),
                    priority: 2,
                    size: TaskSize::M,
                    area_tags: vec![],
                    assignee_principal_id: None,
                },
            )
            .unwrap()
    };
    let a = mk("A");
    let b = mk("B");
    let c = mk("C");

    store.add_dependency(&actor, &b.id, &a.id).unwrap();
    store.add_dependency(&actor, &c.id, &b.id).unwrap();

    // Direct self-cycle and indirect cycle C -> B -> A -> C must be rejected
    assert!(matches!(
        store.add_dependency(&actor, &a.id, &a.id),
        Err(StorageError::CycleDetected) | Err(StorageError::Validation(_))
    ));
    assert!(matches!(
        store.add_dependency(&actor, &a.id, &c.id),
        Err(StorageError::CycleDetected)
    ));

    // Claiming B while A is unfinished must return DependenciesUnmet
    let outcome = store
        .claim_task(
            &actor,
            ClaimRequest {
                project_id: project.id.clone(),
                task_id: b.id.clone(),
                lease_ttl_secs: 180,
                max_concurrent: None,
                branch: None,
                worktree_path: None,
                force: false,
            },
        )
        .unwrap();
    assert!(
        matches!(outcome, ClaimOutcome::DependenciesUnmet { .. }),
        "{outcome:?}"
    );
}

fn test_atomic_lease_race_renew_release_and_pause(store: Arc<dyn Storage>) {
    let (actor, owner, project) = seed_actor_and_project(store.as_ref());
    let task = store
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: project.id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Contested task".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::S,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    // 16 distinct agents racing to claim the same task
    let threads = 16;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::new();
    for i in 0..threads {
        let s = Arc::clone(&store);
        let b = Arc::clone(&barrier);
        let pid = project.id.clone();
        let tid = task.id.clone();
        let owner_id = owner.id.clone();
        let agent = s
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Agent,
                handle: format!(
                    "maya/worker-{i}-{}",
                    ulid::Ulid::new().to_string().to_lowercase()
                ),
                display_name: format!("Worker {i}"),
                owner_principal_id: Some(owner_id.clone()),
                color: Some("sky".into()),
            })
            .unwrap();
        handles.push(thread::spawn(move || {
            let a = ActorContext {
                actor_principal_id: agent.id,
                owner_principal_id: Some(owner_id),
                credential_id: None,
            };
            b.wait();
            s.claim_task(
                &a,
                ClaimRequest {
                    project_id: pid,
                    task_id: tid,
                    lease_ttl_secs: 60,
                    max_concurrent: Some(1),
                    branch: Some("estado/t-1-contested".into()),
                    worktree_path: None,
                    force: false,
                },
            )
            .unwrap()
        }));
    }

    let mut winners = Vec::new();
    let mut already = 0;
    for h in handles {
        match h.join().unwrap() {
            ClaimOutcome::Claimed { lease, .. } => winners.push(lease),
            ClaimOutcome::AlreadyClaimed { .. } => already += 1,
            other => panic!("unexpected claim outcome: {other:?}"),
        }
    }
    assert_eq!(winners.len(), 1, "strictly 1 racer must win atomic lease");
    assert_eq!(already, threads - 1);

    let winner = winners.pop().unwrap();
    let winner_actor = ActorContext {
        actor_principal_id: winner.holder_principal_id.clone(),
        owner_principal_id: Some(owner.id.clone()),
        credential_id: None,
    };

    // Renew with valid token succeeds; wrong token fails
    let renewed = store
        .renew_lease(&winner_actor, &task.id, &winner.lease_token, 120)
        .unwrap();
    assert!(renewed.expires_at_ms >= winner.expires_at_ms);
    assert!(matches!(
        store.renew_lease(&winner_actor, &task.id, "wrong-token", 120),
        Err(StorageError::LeaseMismatch)
    ));

    // Reaping in the future expires the lease and stalls the task
    let reaped = store
        .reap_expired_leases(&actor, &project.id, renewed.expires_at_ms + 1_000)
        .unwrap();
    assert_eq!(reaped, vec![task.id.clone()]);
    assert_eq!(
        store.get_task(&task.id).unwrap().status,
        TaskStatus::Stalled
    );

    // Emergency Brake blocks new claims with ProjectPaused
    store
        .set_project_paused(&actor, &project.id, true, Some("Emergency stop".into()))
        .unwrap();
    let paused_err = store
        .claim_task(
            &winner_actor,
            ClaimRequest {
                project_id: project.id.clone(),
                task_id: task.id.clone(),
                lease_ttl_secs: 60,
                max_concurrent: None,
                branch: None,
                worktree_path: None,
                force: false,
            },
        )
        .unwrap_err();
    assert!(
        matches!(paused_err, StorageError::ProjectPaused { .. }),
        "{paused_err:?}"
    );
}

fn test_capsules_and_checkpoints(store: &dyn Storage) {
    let (actor, _, project) = seed_actor_and_project(store);
    let task = store
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: project.id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Checkpointable task".into(),
                description: String::new(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let cap = store
        .upsert_capsule(
            &actor,
            UpsertCapsuleInput {
                project_id: project.id.clone(),
                entity_kind: CapsuleEntityKind::Task,
                entity_id: task.id.0.clone(),
                goal: Some("Implement SQLite WAL".into()),
                acceptance_criteria: Some("- [ ] Pass conformance".into()),
                plan_md: Some("1. Schema\n2. Queries".into()),
                linked_decisions: Some(vec!["D1".into()]),
                linked_questions: Some(vec![]),
            },
            None,
        )
        .unwrap();
    assert_eq!(cap.goal, "Implement SQLite WAL");

    let cp = store
        .record_checkpoint(
            &actor,
            CheckpointInput {
                project_id: project.id.clone(),
                entity_kind: CapsuleEntityKind::Task,
                entity_id: task.id.0.clone(),
                branch: Some("estado/t-1-sqlite".into()),
                commit_sha: Some("abc1234".into()),
                pr_url: Some("https://github.com/org/repo/pull/9".into()),
                files_touched: vec!["crates/estado-storage-sqlite/src/lib.rs".into()],
                test_status: TestStatus::Passing,
                test_summary: Some("14 passed".into()),
                remaining_steps: vec!["Wire CLI".into()],
                pitfalls: vec!["Keep BEGIN IMMEDIATE".into()],
                note: "Schema green".into(),
            },
        )
        .unwrap();
    assert_eq!(cp.commit_sha.as_deref(), Some("abc1234"));

    // Checkpoint must sync branch/commit_sha/pr_url onto Task row
    let reloaded = store.get_task(&task.id).unwrap();
    assert_eq!(reloaded.branch.as_deref(), Some("estado/t-1-sqlite"));
    assert_eq!(reloaded.commit_sha.as_deref(), Some("abc1234"));
    assert_eq!(
        reloaded.pr_url.as_deref(),
        Some("https://github.com/org/repo/pull/9")
    );
}

fn test_collab_questions_decisions_rooms_threads_and_promote(store: &dyn Storage) {
    let (actor, owner, project) = seed_actor_and_project(store);
    let peer = store
        .ensure_principal(EnsurePrincipalInput {
            kind: PrincipalKind::Agent,
            handle: format!("maya/peer-{}", ulid::Ulid::new().to_string().to_lowercase()),
            display_name: "Peer".into(),
            owner_principal_id: Some(owner.id.clone()),
            color: Some("cyan".into()),
        })
        .unwrap();

    // Question + pick history + answer
    let q = store
        .ask_question(
            &actor,
            AskQuestionInput {
                project_id: project.id.clone(),
                task_id: None,
                epic_id: None,
                title: "Use axum?".into(),
                why: "Async webhooks".into(),
                body: "Detailed comparison".into(),
                options: vec!["axum".into(), "custom".into()],
                priority: 1,
                blocking: true,
                pick: Some(("axum".into(), 85)),
            },
        )
        .unwrap();
    assert_eq!(q.code(), "Q1");
    let q = store
        .propose_pick(
            &actor,
            &q.id,
            "axum + sync storage".into(),
            95,
            Some("confirmed".into()),
        )
        .unwrap();
    assert_eq!(q.current_pick_sure, Some(95));
    assert_eq!(store.list_pick_history(&q.id).unwrap().len(), 2);

    let answered = store
        .answer_question(&actor, &q.id, "Use axum".into())
        .unwrap();
    assert_eq!(answered.state, QuestionState::Answered);

    // Decision + approval
    let d = store
        .create_decision(
            &actor,
            CreateDecisionInput {
                project_id: project.id.clone(),
                question_id: Some(q.id.clone()),
                task_id: None,
                epic_id: None,
                title: "Use axum for server".into(),
                body: "Clean OAuth and SSE".into(),
                alternatives: vec!["custom http.rs".into()],
                status: DecisionStatus::Accepted,
            },
        )
        .unwrap();
    assert_eq!(d.code(), "D1");
    let apr = store
        .record_approval(
            &actor,
            RecordApprovalInput {
                project_id: project.id.clone(),
                entity_kind: EntityKind::Decision,
                entity_id: d.id.0.clone(),
                verdict: ApprovalVerdict::Approved,
                note: Some("LGTM".into()),
                commit_sha: None,
            },
        )
        .unwrap();
    assert_eq!(apr.verdict, ApprovalVerdict::Approved);

    // Room + thread + @mention auto-subscribe + 1-click promote
    let planning = store
        .create_room(
            &actor,
            CreateRoomInput {
                project_id: project.id.clone(),
                slug: "planning".into(),
                name: "Planning".into(),
                description: "Roadmap chat".into(),
                coordinator_watch: true,
            },
        )
        .unwrap();
    let thread = store
        .create_room_thread(&actor, &project.id, &planning.id, "v2 Kickoff".into())
        .unwrap();
    let msg = store
        .post_message(
            &actor,
            PostMessageInput {
                project_id: project.id.clone(),
                thread_id: thread.id.clone(),
                body: "Let's build SQLite WAL storage first".into(),
                mentions: vec![peer.id.clone()],
                reply_to_message_id: None,
                on_behalf_of_principal_id: None,
            },
        )
        .unwrap();
    let subs = store.list_thread_subscriptions(&thread.id).unwrap();
    assert!(
        subs.iter()
            .any(|s| s.principal_id == peer.id && s.state == SubscriptionState::Subscribed),
        "mentioned principal must be auto-subscribed to the specific thread"
    );

    let promoted = store
        .promote_message_to_entity(
            &actor,
            &msg.id,
            EntityKind::Task,
            "SQLite WAL storage".into(),
        )
        .unwrap();
    assert_eq!(promoted.entity_kind, EntityKind::Task);
    assert_eq!(promoted.message.promoted_to_kind, Some(EntityKind::Task));
}

fn test_events_subscribe_backfill_and_tail(store: Arc<dyn Storage>) {
    let (actor, _, project) = seed_actor_and_project(store.as_ref());
    let mut stream = store.subscribe(&project.id, 0).unwrap();

    // Backfill must yield seq 1 (project.created)
    let first = stream
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(first.seq, 1);

    // Live tail write from another thread
    let s = Arc::clone(&store);
    let a = actor.clone();
    let pid = project.id.clone();
    let handle = thread::spawn(move || {
        s.create_task(
            &a,
            CreateTaskInput {
                project_id: pid,
                epic_id: None,
                milestone_id: None,
                title: "Live event task".into(),
                description: String::new(),
                priority: 2,
                size: TaskSize::S,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();
    });

    let second = stream
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    handle.join().unwrap();
    assert_eq!(second.seq, 2);
    assert_eq!(second.kind, "task.created");
}

fn test_fts_search_and_soft_delete(store: &dyn Storage) {
    let (actor, _, project) = seed_actor_and_project(store);
    let task = store
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: project.id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Implement quantum flux capacitor".into(),
                description: "Synchronizes voxel chunk lighting".into(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec![],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let hits = store
        .search(
            &project.id,
            "quantum voxel",
            Some(SearchEntityKind::Task),
            10,
            0,
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entity_id, task.id.0);

    // Soft delete must remove task from FTS5 search results
    store
        .soft_delete_task(&actor, &task.id, Some("obsolete".into()))
        .unwrap();
    let hits_after = store
        .search(&project.id, "quantum", Some(SearchEntityKind::Task), 10, 0)
        .unwrap();
    assert!(hits_after.is_empty());
}

fn test_backup_and_snapshot_roundtrip(store: &dyn Storage, backup_dest: &Path) {
    let (actor, _, project) = seed_actor_and_project(store);
    store
        .create_task(
            &actor,
            CreateTaskInput {
                project_id: project.id.clone(),
                epic_id: None,
                milestone_id: None,
                title: "Exported task".into(),
                description: "Survives snapshot roundtrip".into(),
                priority: 1,
                size: TaskSize::M,
                area_tags: vec!["backup".into()],
                assignee_principal_id: None,
            },
        )
        .unwrap();

    let report = store.backup_to(backup_dest).unwrap();
    assert!(report.quick_check_ok);
    assert!(report.size_bytes > 0);
    assert!(backup_dest.is_file());

    let snap = store.export_snapshot(&project.id).unwrap();
    assert_eq!(snap.tasks.len(), 1);
    assert_eq!(snap.tasks[0].title, "Exported task");

    // Re-importing under a fresh slug must preserve task & entity structure
    let mut cloned = snap.clone();
    cloned.project.id = ProjectId::new();
    cloned.project.slug = format!("{}-reimport", snap.project.slug);
    let reimported = store.import_snapshot(&actor, &cloned).unwrap();
    let tasks = store
        .list_tasks(&reimported.id, &TaskFilter::default())
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].title, "Exported task");
}
