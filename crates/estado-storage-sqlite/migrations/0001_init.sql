-- Estado v2 Canonical SQLite Schema (Migration 0001)
-- Convention: all *_ms columns store UTC Unix epoch milliseconds (INTEGER).

CREATE TABLE IF NOT EXISTS schema_migrations (
    version       INTEGER PRIMARY KEY,
    name          TEXT NOT NULL,
    applied_at_ms INTEGER NOT NULL
);

-- ============================================================================
-- 1. Principals (minimal in Phase 1; extended with RBAC/credentials in Phase 2)
-- ============================================================================
CREATE TABLE principals (
    id                 TEXT PRIMARY KEY,
    kind               TEXT NOT NULL CHECK (kind IN ('human', 'agent')),
    handle             TEXT NOT NULL UNIQUE,
    display_name       TEXT NOT NULL,
    owner_principal_id TEXT REFERENCES principals(id),
    color              TEXT,
    active             INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL
);
CREATE INDEX idx_principals_owner ON principals(owner_principal_id);

-- ============================================================================
-- 2. Projects
-- ============================================================================
CREATE TABLE projects (
    id                   TEXT PRIMARY KEY,
    slug                 TEXT NOT NULL UNIQUE,
    name                 TEXT NOT NULL,
    description          TEXT NOT NULL DEFAULT '',
    root_path            TEXT,
    code_mode            TEXT NOT NULL DEFAULT 'local_git'
                             CHECK (code_mode IN ('local_git', 'github')),
    paused               INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
    paused_reason        TEXT,
    paused_at_ms         INTEGER,
    patrol_interval_secs INTEGER NOT NULL DEFAULT 1800 CHECK (patrol_interval_secs >= 0),
    inbound_trust_policy TEXT NOT NULL DEFAULT 'project_members_only'
                             CHECK (inbound_trust_policy IN (
                                 'project_members_only', 'repo_collaborators', 'outbound_only'
                             )),
    max_gate_retries     INTEGER NOT NULL DEFAULT 3 CHECK (max_gate_retries >= 1),
    next_milestone_num   INTEGER NOT NULL DEFAULT 0,
    next_epic_num        INTEGER NOT NULL DEFAULT 0,
    next_task_num        INTEGER NOT NULL DEFAULT 0,
    next_question_num    INTEGER NOT NULL DEFAULT 0,
    next_decision_num    INTEGER NOT NULL DEFAULT 0,
    next_seq             INTEGER NOT NULL DEFAULT 0,
    version              INTEGER NOT NULL DEFAULT 1,
    created_at_ms        INTEGER NOT NULL,
    updated_at_ms        INTEGER NOT NULL
);

-- ============================================================================
-- 3. Milestones (MS#) & Epics (E#)
-- ============================================================================
CREATE TABLE milestones (
    id            TEXT PRIMARY KEY,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    num           INTEGER NOT NULL CHECK (num >= 1),
    slug          TEXT NOT NULL,
    title         TEXT NOT NULL,
    description   TEXT NOT NULL DEFAULT '',
    target_date   TEXT,
    status        TEXT NOT NULL DEFAULT 'open'
                      CHECK (status IN ('open', 'done', 'cancelled')),
    sort_order    INTEGER NOT NULL DEFAULT 0,
    version       INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    closed_at_ms  INTEGER,
    UNIQUE (project_id, num),
    UNIQUE (project_id, slug)
);
CREATE INDEX idx_milestones_project_status ON milestones(project_id, status, sort_order);

CREATE TABLE epics (
    id            TEXT PRIMARY KEY,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    num           INTEGER NOT NULL CHECK (num >= 1),
    milestone_id  TEXT REFERENCES milestones(id) ON DELETE SET NULL,
    title         TEXT NOT NULL,
    outcome       TEXT NOT NULL DEFAULT '',
    description   TEXT NOT NULL DEFAULT '',
    status        TEXT NOT NULL DEFAULT 'defined'
                      CHECK (status IN (
                          'defined', 'in_progress', 'in_review', 'stalled', 'done', 'cancelled'
                      )),
    priority      INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
    sort_order    INTEGER NOT NULL DEFAULT 0,
    version       INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    closed_at_ms  INTEGER,
    UNIQUE (project_id, num)
);
CREATE INDEX idx_epics_project_ms ON epics(project_id, milestone_id, status);

-- ============================================================================
-- 4. Tasks & Subtasks (2-level) + Dependencies + State Spans + Leases + Ledger
-- ============================================================================
CREATE TABLE tasks (
    id                      TEXT PRIMARY KEY,
    project_id              TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    epic_id                 TEXT REFERENCES epics(id) ON DELETE SET NULL,
    milestone_id            TEXT REFERENCES milestones(id) ON DELETE SET NULL,
    parent_task_id          TEXT REFERENCES tasks(id) ON DELETE CASCADE,
    task_num                INTEGER NOT NULL CHECK (task_num >= 1),
    sub_num                 INTEGER CHECK (sub_num IS NULL OR sub_num >= 1),
    next_sub_num            INTEGER NOT NULL DEFAULT 0,
    code                    TEXT NOT NULL,
    title                   TEXT NOT NULL,
    description             TEXT NOT NULL DEFAULT '',
    status                  TEXT NOT NULL DEFAULT 'defined'
                                CHECK (status IN (
                                    'defined', 'in_progress', 'in_review',
                                    'stalled', 'done', 'cancelled', 'failed'
                                )),
    priority                INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
    size                    TEXT NOT NULL DEFAULT 'M'
                                CHECK (size IN ('XS', 'S', 'M', 'L', 'XL')),
    size_weight             INTEGER NOT NULL DEFAULT 4
                                CHECK (size_weight IN (1, 2, 4, 8, 16)),
    area_tags_json          TEXT NOT NULL DEFAULT '[]',
    pct                     INTEGER NOT NULL DEFAULT 0 CHECK (pct BETWEEN 0 AND 100),
    status_msg              TEXT,
    stall_reason            TEXT,
    stall_question_id       TEXT,
    assignee_principal_id   TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_by_principal_id TEXT REFERENCES principals(id) ON DELETE SET NULL,
    active_ms_accum         INTEGER NOT NULL DEFAULT 0 CHECK (active_ms_accum >= 0),
    blocked_ms_accum        INTEGER NOT NULL DEFAULT 0 CHECK (blocked_ms_accum >= 0),
    pace_drift_level        INTEGER NOT NULL DEFAULT 0 CHECK (pace_drift_level IN (0, 1, 2)),
    branch                  TEXT,
    commit_sha              TEXT,
    pr_url                  TEXT,
    no_commit               INTEGER NOT NULL DEFAULT 0 CHECK (no_commit IN (0, 1)),
    review_cycle            INTEGER NOT NULL DEFAULT 0,
    harness_retry_count     INTEGER NOT NULL DEFAULT 0,
    completed_at_ms         INTEGER,
    deleted_at_ms           INTEGER,
    version                 INTEGER NOT NULL DEFAULT 1,
    created_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL,

    -- Strict max 2-level hierarchy invariant
    CHECK (
        (parent_task_id IS NULL AND sub_num IS NULL) OR
        (parent_task_id IS NOT NULL AND sub_num IS NOT NULL)
    ),
    -- Strict <= 99% / 100% completion invariant enforced at DB level
    CHECK (status = 'done' OR pct <= 99),
    CHECK (status != 'done' OR pct = 100),
    CHECK (status != 'defined' OR pct = 0),
    -- Size <-> weight bijection
    CHECK (
        (size = 'XS' AND size_weight = 1) OR
        (size = 'S'  AND size_weight = 2) OR
        (size = 'M'  AND size_weight = 4) OR
        (size = 'L'  AND size_weight = 8) OR
        (size = 'XL' AND size_weight = 16)
    )
);
CREATE UNIQUE INDEX idx_tasks_project_code ON tasks(project_id, code);
CREATE INDEX idx_tasks_project_status ON tasks(project_id, status, priority) WHERE deleted_at_ms IS NULL;
CREATE INDEX idx_tasks_parent ON tasks(parent_task_id) WHERE parent_task_id IS NOT NULL AND deleted_at_ms IS NULL;
CREATE INDEX idx_tasks_epic ON tasks(epic_id) WHERE epic_id IS NOT NULL AND deleted_at_ms IS NULL;
CREATE INDEX idx_tasks_milestone ON tasks(milestone_id) WHERE milestone_id IS NOT NULL AND deleted_at_ms IS NULL;
CREATE INDEX idx_tasks_timekeeper ON tasks(project_id, size, completed_at_ms DESC)
    WHERE status = 'done' AND deleted_at_ms IS NULL AND active_ms_accum > 0;

CREATE TABLE task_dependencies (
    project_id         TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    task_id            TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    depends_on_task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    created_at_ms      INTEGER NOT NULL,
    PRIMARY KEY (task_id, depends_on_task_id),
    CHECK (task_id != depends_on_task_id)
);
CREATE INDEX idx_task_deps_reverse ON task_dependencies(project_id, depends_on_task_id);

-- Normalized atomic leases
CREATE TABLE task_leases (
    task_id             TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    project_id          TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    holder_principal_id TEXT NOT NULL REFERENCES principals(id),
    credential_id       TEXT,
    lease_token         TEXT NOT NULL,
    branch              TEXT,
    worktree_path       TEXT,
    acquired_at_ms      INTEGER NOT NULL,
    renewed_at_ms       INTEGER NOT NULL,
    expires_at_ms       INTEGER NOT NULL,
    version             INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX idx_leases_expiry ON task_leases(expires_at_ms);
CREATE INDEX idx_leases_holder ON task_leases(project_id, holder_principal_id);

-- Unified state-span ledger powering Timekeeper (75.7) and Analyst (82.2)
CREATE TABLE task_state_spans (
    id                 TEXT PRIMARY KEY,
    project_id         TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    task_id            TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    status             TEXT NOT NULL CHECK (status IN (
                           'defined', 'in_progress', 'in_review',
                           'stalled', 'done', 'cancelled', 'failed'
                       )),
    stall_kind         TEXT,
    stall_question_id  TEXT,
    actor_principal_id TEXT REFERENCES principals(id) ON DELETE SET NULL,
    started_at_ms      INTEGER NOT NULL,
    ended_at_ms        INTEGER
);
CREATE INDEX idx_spans_task_open ON task_state_spans(task_id) WHERE ended_at_ms IS NULL;
CREATE INDEX idx_spans_project_time ON task_state_spans(project_id, started_at_ms, ended_at_ms);

-- Append-only scope ledger for O(buckets) burnup & scope-creep delta
CREATE TABLE scope_ledger (
    id                 TEXT PRIMARY KEY,
    project_id         TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    milestone_id       TEXT REFERENCES milestones(id) ON DELETE SET NULL,
    epic_id            TEXT REFERENCES epics(id) ON DELETE SET NULL,
    task_id            TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    delta_total_weight INTEGER NOT NULL DEFAULT 0,
    delta_done_weight  INTEGER NOT NULL DEFAULT 0,
    reason             TEXT NOT NULL CHECK (reason IN (
                           'created', 'resized', 'completed', 'reopened',
                           'cancelled', 'deleted', 'moved_scope'
                       )),
    event_seq          INTEGER NOT NULL,
    created_at_ms      INTEGER NOT NULL
);
CREATE INDEX idx_scope_ledger_project ON scope_ledger(project_id, created_at_ms);
CREATE INDEX idx_scope_ledger_milestone ON scope_ledger(project_id, milestone_id, created_at_ms);

-- ============================================================================
-- 5. Context Capsules (1:1 durable structured checkpoint per Epic or Task)
-- ============================================================================
CREATE TABLE context_capsules (
    id                    TEXT PRIMARY KEY,
    project_id            TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    entity_kind           TEXT NOT NULL CHECK (entity_kind IN ('epic', 'task')),
    entity_id             TEXT NOT NULL,
    goal                  TEXT NOT NULL DEFAULT '',
    acceptance_criteria   TEXT NOT NULL DEFAULT '',
    plan_md               TEXT NOT NULL DEFAULT '',
    linked_decisions_json TEXT NOT NULL DEFAULT '[]',
    linked_questions_json TEXT NOT NULL DEFAULT '[]',
    branch                TEXT,
    commit_sha            TEXT,
    pr_url                TEXT,
    files_touched_json    TEXT NOT NULL DEFAULT '[]',
    test_status           TEXT NOT NULL DEFAULT 'unknown'
                              CHECK (test_status IN ('unknown', 'passing', 'failing', 'skipped')),
    test_summary          TEXT,
    remaining_steps_json  TEXT NOT NULL DEFAULT '[]',
    pitfalls_json         TEXT NOT NULL DEFAULT '[]',
    checkpoint_note       TEXT,
    checkpointed_by       TEXT REFERENCES principals(id) ON DELETE SET NULL,
    checkpointed_at_ms    INTEGER,
    version               INTEGER NOT NULL DEFAULT 1,
    created_at_ms         INTEGER NOT NULL,
    updated_at_ms         INTEGER NOT NULL,
    UNIQUE (entity_kind, entity_id)
);
CREATE INDEX idx_capsules_project ON context_capsules(project_id, entity_kind);

-- ============================================================================
-- 6. Questions, Pick History, Decisions & Approvals
-- ============================================================================
CREATE TABLE questions (
    id                TEXT PRIMARY KEY,
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    num               INTEGER NOT NULL CHECK (num >= 1),
    task_id           TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    epic_id           TEXT REFERENCES epics(id) ON DELETE SET NULL,
    title             TEXT NOT NULL,
    why               TEXT NOT NULL DEFAULT '',
    body              TEXT NOT NULL DEFAULT '',
    options_json      TEXT NOT NULL DEFAULT '[]',
    state             TEXT NOT NULL DEFAULT 'open'
                          CHECK (state IN ('open', 'answered', 'retired')),
    priority          INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
    blocking          INTEGER NOT NULL DEFAULT 0 CHECK (blocking IN (0, 1)),
    current_pick      TEXT,
    current_pick_sure INTEGER CHECK (current_pick_sure IS NULL OR current_pick_sure BETWEEN 0 AND 100),
    current_pick_by   TEXT REFERENCES principals(id) ON DELETE SET NULL,
    answer_summary    TEXT,
    answered_by       TEXT REFERENCES principals(id) ON DELETE SET NULL,
    retire_reason     TEXT,
    asked_by          TEXT REFERENCES principals(id) ON DELETE SET NULL,
    version           INTEGER NOT NULL DEFAULT 1,
    created_at_ms     INTEGER NOT NULL,
    updated_at_ms     INTEGER NOT NULL,
    resolved_at_ms    INTEGER,
    UNIQUE (project_id, num)
);
CREATE INDEX idx_questions_project_state ON questions(project_id, state, priority);
CREATE INDEX idx_questions_task ON questions(task_id) WHERE task_id IS NOT NULL;

CREATE TABLE pick_history (
    id            TEXT PRIMARY KEY,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    question_id   TEXT NOT NULL REFERENCES questions(id) ON DELETE CASCADE,
    principal_id  TEXT REFERENCES principals(id) ON DELETE SET NULL,
    pick_text     TEXT NOT NULL,
    sure_pct      INTEGER NOT NULL CHECK (sure_pct BETWEEN 0 AND 100),
    rationale     TEXT,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX idx_pick_history_q ON pick_history(question_id, created_at_ms);

CREATE TABLE decisions (
    id                        TEXT PRIMARY KEY,
    project_id                TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    num                       INTEGER NOT NULL CHECK (num >= 1),
    question_id               TEXT REFERENCES questions(id) ON DELETE SET NULL,
    task_id                   TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    epic_id                   TEXT REFERENCES epics(id) ON DELETE SET NULL,
    title                     TEXT NOT NULL,
    body                      TEXT NOT NULL DEFAULT '',
    alternatives_json         TEXT NOT NULL DEFAULT '[]',
    status                    TEXT NOT NULL DEFAULT 'accepted'
                                  CHECK (status IN ('proposed', 'accepted', 'superseded', 'rejected')),
    superseded_by_decision_id TEXT REFERENCES decisions(id) ON DELETE SET NULL,
    decided_by                TEXT REFERENCES principals(id) ON DELETE SET NULL,
    version                   INTEGER NOT NULL DEFAULT 1,
    created_at_ms             INTEGER NOT NULL,
    updated_at_ms             INTEGER NOT NULL,
    UNIQUE (project_id, num)
);
CREATE INDEX idx_decisions_project ON decisions(project_id, status, num);

CREATE TABLE approvals (
    id            TEXT PRIMARY KEY,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    entity_kind   TEXT NOT NULL CHECK (entity_kind IN ('milestone', 'epic', 'task', 'question', 'decision')),
    entity_id     TEXT NOT NULL,
    principal_id  TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    verdict       TEXT NOT NULL CHECK (verdict IN ('pending', 'approved', 'changes_requested', 'rejected')),
    note          TEXT,
    commit_sha    TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (entity_kind, entity_id, principal_id)
);
CREATE INDEX idx_approvals_entity ON approvals(project_id, entity_kind, entity_id);

-- ============================================================================
-- 7. Unified Rooms, Threads, Thread Subscriptions & Messages
-- ============================================================================
CREATE TABLE rooms (
    id                TEXT PRIMARY KEY,
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug              TEXT NOT NULL,
    name              TEXT NOT NULL,
    description       TEXT NOT NULL DEFAULT '',
    coordinator_watch INTEGER NOT NULL DEFAULT 0 CHECK (coordinator_watch IN (0, 1)),
    archived          INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    created_at_ms     INTEGER NOT NULL,
    updated_at_ms     INTEGER NOT NULL,
    UNIQUE (project_id, slug)
);

CREATE TABLE threads (
    id                   TEXT PRIMARY KEY,
    project_id           TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    scope_kind           TEXT NOT NULL CHECK (scope_kind IN ('room', 'entity')),
    room_id              TEXT REFERENCES rooms(id) ON DELETE CASCADE,
    entity_kind          TEXT CHECK (entity_kind IS NULL OR entity_kind IN (
                             'milestone', 'epic', 'task', 'question', 'decision'
                         )),
    entity_id            TEXT,
    title                TEXT NOT NULL DEFAULT '',
    root_message_id      TEXT,
    promoted_entity_kind TEXT,
    promoted_entity_id   TEXT,
    status               TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved', 'archived')),
    next_msg_seq         INTEGER NOT NULL DEFAULT 0,
    created_by           TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms        INTEGER NOT NULL,
    updated_at_ms        INTEGER NOT NULL,
    last_message_at_ms   INTEGER,
    CHECK (
        (scope_kind = 'room'   AND room_id IS NOT NULL AND entity_kind IS NULL     AND entity_id IS NULL) OR
        (scope_kind = 'entity' AND room_id IS NULL     AND entity_kind IS NOT NULL AND entity_id IS NOT NULL)
    )
);
CREATE UNIQUE INDEX idx_threads_entity_unique
    ON threads(project_id, entity_kind, entity_id) WHERE scope_kind = 'entity';
CREATE INDEX idx_threads_room ON threads(project_id, room_id, last_message_at_ms DESC)
    WHERE scope_kind = 'room';

CREATE TABLE thread_subscriptions (
    thread_id            TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    principal_id         TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    state                TEXT NOT NULL DEFAULT 'subscribed' CHECK (state IN ('subscribed', 'muted')),
    reason               TEXT NOT NULL CHECK (reason IN (
                             'mentioned', 'authored', 'added', 'assigned', 'coordinator_watch'
                         )),
    last_read_message_id TEXT,
    last_read_seq        INTEGER NOT NULL DEFAULT 0,
    created_at_ms        INTEGER NOT NULL,
    updated_at_ms        INTEGER NOT NULL,
    PRIMARY KEY (thread_id, principal_id)
);
CREATE INDEX idx_thread_subs_principal ON thread_subscriptions(principal_id, state);

CREATE TABLE messages (
    id                        TEXT PRIMARY KEY,
    project_id                TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    thread_id                 TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    seq_in_thread             INTEGER NOT NULL CHECK (seq_in_thread >= 1),
    author_principal_id       TEXT REFERENCES principals(id) ON DELETE SET NULL,
    on_behalf_of_principal_id TEXT REFERENCES principals(id) ON DELETE SET NULL,
    body                      TEXT NOT NULL,
    mentions_json             TEXT NOT NULL DEFAULT '[]',
    reply_to_message_id       TEXT REFERENCES messages(id) ON DELETE SET NULL,
    promoted_to_kind          TEXT,
    promoted_to_id            TEXT,
    edited_at_ms              INTEGER,
    deleted_at_ms             INTEGER,
    created_at_ms             INTEGER NOT NULL,
    UNIQUE (thread_id, seq_in_thread)
);
CREATE INDEX idx_messages_thread ON messages(thread_id, seq_in_thread);

-- ============================================================================
-- 8. Append-Only Events Audit Log (monotone seq per project)
-- ============================================================================
CREATE TABLE events (
    id                  TEXT PRIMARY KEY,
    project_id          TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    seq                 INTEGER NOT NULL CHECK (seq >= 1),
    kind                TEXT NOT NULL,
    entity_kind         TEXT,
    entity_id           TEXT,
    actor_principal_id  TEXT NOT NULL REFERENCES principals(id),
    owner_principal_id  TEXT REFERENCES principals(id),
    credential_id       TEXT,
    origin_connector_id TEXT,
    payload_json        TEXT NOT NULL,
    created_at_ms       INTEGER NOT NULL,
    UNIQUE (project_id, seq)
);
CREATE INDEX idx_events_project_seq ON events(project_id, seq);
CREATE INDEX idx_events_entity ON events(project_id, entity_kind, entity_id, seq);
CREATE INDEX idx_events_kind ON events(project_id, kind, seq);

-- ============================================================================
-- 9. Unified FTS5 Full-Text Search (external-content over search_documents)
-- ============================================================================
CREATE TABLE search_documents (
    rowid         INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id    TEXT NOT NULL,
    entity_kind   TEXT NOT NULL CHECK (entity_kind IN (
                      'epic', 'task', 'question', 'decision', 'capsule', 'message'
                  )),
    entity_id     TEXT NOT NULL,
    code          TEXT NOT NULL DEFAULT '',
    title         TEXT NOT NULL DEFAULT '',
    body          TEXT NOT NULL DEFAULT '',
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (entity_kind, entity_id)
);
CREATE INDEX idx_search_docs_project ON search_documents(project_id, entity_kind);

CREATE VIRTUAL TABLE fts_index USING fts5(
    title,
    body,
    content = 'search_documents',
    content_rowid = 'rowid',
    tokenize = 'porter unicode61 remove_diacritics 2'
);

-- FTS5 sync triggers on search_documents
CREATE TRIGGER trg_sdocs_ai AFTER INSERT ON search_documents BEGIN
    INSERT INTO fts_index(rowid, title, body) VALUES (new.rowid, new.title, new.body);
END;
CREATE TRIGGER trg_sdocs_ad AFTER DELETE ON search_documents BEGIN
    INSERT INTO fts_index(fts_index, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
END;
CREATE TRIGGER trg_sdocs_au AFTER UPDATE ON search_documents BEGIN
    INSERT INTO fts_index(fts_index, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
    INSERT INTO fts_index(rowid, title, body) VALUES (new.rowid, new.title, new.body);
END;

-- Tasks -> search_documents
CREATE TRIGGER trg_tasks_fts_ins AFTER INSERT ON tasks WHEN new.deleted_at_ms IS NULL BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'task', new.id, new.code, new.title,
            new.description || ' ' || COALESCE(new.status_msg, '') || ' ' || COALESCE(new.stall_reason, ''),
            new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_tasks_fts_upd AFTER UPDATE OF code, title, description, status_msg, stall_reason, deleted_at_ms ON tasks BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'task' AND entity_id = new.id AND new.deleted_at_ms IS NOT NULL;
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    SELECT new.project_id, 'task', new.id, new.code, new.title,
           new.description || ' ' || COALESCE(new.status_msg, '') || ' ' || COALESCE(new.stall_reason, ''),
           new.updated_at_ms
    WHERE new.deleted_at_ms IS NULL
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_tasks_fts_del AFTER DELETE ON tasks BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'task' AND entity_id = old.id;
END;

-- Epics -> search_documents
CREATE TRIGGER trg_epics_fts_ins AFTER INSERT ON epics BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'epic', new.id, 'E' || new.num, new.title,
            new.outcome || ' ' || new.description, new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_epics_fts_upd AFTER UPDATE OF title, outcome, description ON epics BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'epic', new.id, 'E' || new.num, new.title,
            new.outcome || ' ' || new.description, new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_epics_fts_del AFTER DELETE ON epics BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'epic' AND entity_id = old.id;
END;

-- Questions -> search_documents
CREATE TRIGGER trg_questions_fts_ins AFTER INSERT ON questions BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'question', new.id, 'Q' || new.num, new.title,
            new.why || ' ' || new.body || ' ' || COALESCE(new.current_pick, '') || ' ' || COALESCE(new.answer_summary, ''),
            new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_questions_fts_upd AFTER UPDATE OF title, why, body, current_pick, answer_summary ON questions BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'question', new.id, 'Q' || new.num, new.title,
            new.why || ' ' || new.body || ' ' || COALESCE(new.current_pick, '') || ' ' || COALESCE(new.answer_summary, ''),
            new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_questions_fts_del AFTER DELETE ON questions BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'question' AND entity_id = old.id;
END;

-- Decisions -> search_documents
CREATE TRIGGER trg_decisions_fts_ins AFTER INSERT ON decisions BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'decision', new.id, 'D' || new.num, new.title,
            new.body || ' ' || new.alternatives_json, new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_decisions_fts_upd AFTER UPDATE OF title, body, alternatives_json ON decisions BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'decision', new.id, 'D' || new.num, new.title,
            new.body || ' ' || new.alternatives_json, new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_decisions_fts_del AFTER DELETE ON decisions BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'decision' AND entity_id = old.id;
END;

-- Context Capsules -> search_documents
CREATE TRIGGER trg_capsules_fts_ins AFTER INSERT ON context_capsules BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'capsule', new.entity_id, new.entity_kind, new.goal,
            new.acceptance_criteria || ' ' || new.plan_md || ' ' || COALESCE(new.checkpoint_note, '')
            || ' ' || new.remaining_steps_json || ' ' || new.pitfalls_json,
            new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_capsules_fts_upd AFTER UPDATE OF goal, acceptance_criteria, plan_md, checkpoint_note, remaining_steps_json, pitfalls_json ON context_capsules BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'capsule', new.entity_id, new.entity_kind, new.goal,
            new.acceptance_criteria || ' ' || new.plan_md || ' ' || COALESCE(new.checkpoint_note, '')
            || ' ' || new.remaining_steps_json || ' ' || new.pitfalls_json,
            new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_capsules_fts_del AFTER DELETE ON context_capsules BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'capsule' AND entity_id = old.entity_id;
END;

-- Messages -> search_documents
CREATE TRIGGER trg_messages_fts_ins AFTER INSERT ON messages WHEN new.deleted_at_ms IS NULL BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'message', new.id, new.thread_id, '', new.body, new.created_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_messages_fts_upd AFTER UPDATE OF body, deleted_at_ms ON messages BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'message' AND entity_id = new.id AND new.deleted_at_ms IS NOT NULL;
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    SELECT new.project_id, 'message', new.id, new.thread_id, '', new.body, COALESCE(new.edited_at_ms, new.created_at_ms)
    WHERE new.deleted_at_ms IS NULL
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_messages_fts_del AFTER DELETE ON messages BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'message' AND entity_id = old.id;
END;
