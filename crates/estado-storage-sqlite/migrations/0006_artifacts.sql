-- First-class Artifacts (`A#`), immutable revision snapshots, FTS5 indexing, and
-- `entity_kind = 'artifact'` support across threads, approvals, participants, inbox, and search.

-- ============================================================================
-- 1. Artifacts & Artifact Revisions
-- ============================================================================
CREATE TABLE artifacts (
    id                     TEXT PRIMARY KEY,
    project_id             TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    num                    INTEGER NOT NULL CHECK (num >= 1),
    kind                   TEXT NOT NULL CHECK (kind IN (
                               'plan', 'report', 'spec', 'review',
                               'verification', 'diff_summary', 'attachment'
                           )),
    status                 TEXT NOT NULL DEFAULT 'draft' CHECK (status IN (
                               'draft', 'in_review', 'approved', 'superseded', 'archived'
                           )),
    title                  TEXT NOT NULL,
    summary                TEXT NOT NULL DEFAULT '',
    content_md             TEXT NOT NULL DEFAULT '',
    mime_type              TEXT NOT NULL DEFAULT 'text/markdown',
    repo_path              TEXT,
    external_url           TEXT,
    entity_kind            TEXT CHECK (entity_kind IS NULL OR entity_kind IN (
                               'milestone', 'epic', 'task', 'question', 'decision', 'artifact'
                           )),
    entity_id              TEXT,
    commit_sha             TEXT,
    version                INTEGER NOT NULL DEFAULT 1,
    supersedes_artifact_id TEXT REFERENCES artifacts(id) ON DELETE SET NULL,
    created_by             TEXT REFERENCES principals(id) ON DELETE SET NULL,
    updated_by             TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms          INTEGER NOT NULL,
    updated_at_ms          INTEGER NOT NULL,
    deleted_at_ms          INTEGER,
    UNIQUE (project_id, num)
);
CREATE INDEX idx_artifacts_project ON artifacts(project_id, status, kind, num);
CREATE INDEX idx_artifacts_entity ON artifacts(project_id, entity_kind, entity_id);

CREATE TABLE artifact_revisions (
    id            TEXT PRIMARY KEY,
    artifact_id   TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    version       INTEGER NOT NULL CHECK (version >= 1),
    status        TEXT NOT NULL CHECK (status IN (
                      'draft', 'in_review', 'approved', 'superseded', 'archived'
                  )),
    title         TEXT NOT NULL,
    summary       TEXT NOT NULL DEFAULT '',
    content_md    TEXT NOT NULL DEFAULT '',
    commit_sha    TEXT,
    edited_by     TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    UNIQUE (artifact_id, version)
);
CREATE INDEX idx_artifact_revisions_artifact ON artifact_revisions(artifact_id, version DESC);

-- ============================================================================
-- 2. Extend entity_kind CHECK constraints to include 'artifact'
-- ============================================================================

-- 2a. approvals
CREATE TABLE approvals_new (
    id            TEXT PRIMARY KEY,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    entity_kind   TEXT NOT NULL CHECK (entity_kind IN (
                      'milestone', 'epic', 'task', 'question', 'decision', 'artifact'
                  )),
    entity_id     TEXT NOT NULL,
    principal_id  TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    verdict       TEXT NOT NULL CHECK (verdict IN ('pending', 'approved', 'changes_requested', 'rejected')),
    note          TEXT,
    commit_sha    TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (entity_kind, entity_id, principal_id)
);
INSERT INTO approvals_new (
    id, project_id, entity_kind, entity_id, principal_id, verdict, note, commit_sha,
    created_at_ms, updated_at_ms
)
SELECT id, project_id, entity_kind, entity_id, principal_id, verdict, note, commit_sha,
       created_at_ms, updated_at_ms
FROM approvals;
DROP TABLE approvals;
ALTER TABLE approvals_new RENAME TO approvals;
CREATE INDEX idx_approvals_entity ON approvals(project_id, entity_kind, entity_id);

-- 2b. threads
CREATE TABLE threads_new (
    id                   TEXT PRIMARY KEY,
    project_id           TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    scope_kind           TEXT NOT NULL CHECK (scope_kind IN ('room', 'entity')),
    room_id              TEXT REFERENCES rooms(id) ON DELETE CASCADE,
    entity_kind          TEXT CHECK (entity_kind IS NULL OR entity_kind IN (
                             'milestone', 'epic', 'task', 'question', 'decision', 'artifact'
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
INSERT INTO threads_new (
    id, project_id, scope_kind, room_id, entity_kind, entity_id, title, root_message_id,
    promoted_entity_kind, promoted_entity_id, status, next_msg_seq, created_by,
    created_at_ms, updated_at_ms, last_message_at_ms
)
SELECT id, project_id, scope_kind, room_id, entity_kind, entity_id, title, root_message_id,
       promoted_entity_kind, promoted_entity_id, status, next_msg_seq, created_by,
       created_at_ms, updated_at_ms, last_message_at_ms
FROM threads;
DROP TABLE threads;
ALTER TABLE threads_new RENAME TO threads;
CREATE UNIQUE INDEX idx_threads_entity_unique
    ON threads(project_id, entity_kind, entity_id) WHERE scope_kind = 'entity';
CREATE INDEX idx_threads_room ON threads(project_id, room_id, last_message_at_ms DESC)
    WHERE scope_kind = 'room';

-- 2c. entity_participants
CREATE TABLE entity_participants_new (
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    entity_kind   TEXT NOT NULL CHECK (entity_kind IN (
                      'milestone', 'epic', 'task', 'question', 'decision', 'artifact'
                  )),
    entity_id     TEXT NOT NULL,
    principal_id  TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    role          TEXT NOT NULL CHECK (role IN ('assignee', 'reviewer', 'approver', 'watcher')),
    added_by      TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, entity_kind, entity_id, principal_id, role)
);
INSERT INTO entity_participants_new (
    project_id, entity_kind, entity_id, principal_id, role, added_by, created_at_ms
)
SELECT project_id, entity_kind, entity_id, principal_id, role, added_by, created_at_ms
FROM entity_participants;
DROP TABLE entity_participants;
ALTER TABLE entity_participants_new RENAME TO entity_participants;

-- 2d. inbox_items
CREATE TABLE inbox_items_new (
    id                     TEXT PRIMARY KEY,
    project_id             TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    recipient_principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    tier                   TEXT NOT NULL CHECK (tier IN ('blocking', 'ready_fyi', 'background')),
    kind                   TEXT NOT NULL,
    entity_kind            TEXT CHECK (entity_kind IS NULL OR entity_kind IN (
                               'milestone', 'epic', 'task', 'question', 'decision', 'artifact'
                           )),
    entity_id              TEXT,
    thread_id              TEXT REFERENCES threads(id) ON DELETE CASCADE,
    message_id             TEXT,
    payload_json           TEXT NOT NULL,
    dedupe_key             TEXT,
    created_at_ms          INTEGER NOT NULL,
    delivered_at_ms        INTEGER,
    read_at_ms             INTEGER,
    acked_at_ms            INTEGER
);
INSERT INTO inbox_items_new (
    id, project_id, recipient_principal_id, tier, kind, entity_kind, entity_id,
    thread_id, message_id, payload_json, dedupe_key, created_at_ms,
    delivered_at_ms, read_at_ms, acked_at_ms
)
SELECT id, project_id, recipient_principal_id, tier, kind, entity_kind, entity_id,
       thread_id, message_id, payload_json, dedupe_key, created_at_ms,
       delivered_at_ms, read_at_ms, acked_at_ms
FROM inbox_items;
DROP TABLE inbox_items;
ALTER TABLE inbox_items_new RENAME TO inbox_items;
CREATE INDEX idx_inbox_open ON inbox_items(recipient_principal_id, tier, created_at_ms)
    WHERE acked_at_ms IS NULL;
CREATE UNIQUE INDEX idx_inbox_dedupe ON inbox_items(recipient_principal_id, dedupe_key)
    WHERE dedupe_key IS NOT NULL AND acked_at_ms IS NULL;

-- 2e. search_documents + FTS5 triggers for artifacts
-- Disable trigger-rewrite validation across the atomic drop+rename of search_documents
-- (existing triggers on tasks/epics/questions/decisions/capsules/messages still target search_documents).
PRAGMA legacy_alter_table = ON;
DROP TRIGGER IF EXISTS trg_sdocs_ai;
DROP TRIGGER IF EXISTS trg_sdocs_ad;
DROP TRIGGER IF EXISTS trg_sdocs_au;

CREATE TABLE search_documents_new (
    rowid         INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id    TEXT NOT NULL,
    entity_kind   TEXT NOT NULL CHECK (entity_kind IN (
                      'epic', 'task', 'question', 'decision', 'capsule', 'message', 'artifact'
                  )),
    entity_id     TEXT NOT NULL,
    code          TEXT NOT NULL DEFAULT '',
    title         TEXT NOT NULL DEFAULT '',
    body          TEXT NOT NULL DEFAULT '',
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (entity_kind, entity_id)
);
INSERT INTO search_documents_new (
    rowid, project_id, entity_kind, entity_id, code, title, body, updated_at_ms
)
SELECT rowid, project_id, entity_kind, entity_id, code, title, body, updated_at_ms
FROM search_documents;
DROP TABLE search_documents;
ALTER TABLE search_documents_new RENAME TO search_documents;
PRAGMA legacy_alter_table = OFF;
CREATE INDEX idx_search_docs_project ON search_documents(project_id, entity_kind);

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

INSERT INTO fts_index(fts_index) VALUES('rebuild');

-- Artifacts -> search_documents
CREATE TRIGGER trg_artifacts_fts_ins AFTER INSERT ON artifacts WHEN new.deleted_at_ms IS NULL BEGIN
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    VALUES (new.project_id, 'artifact', new.id, 'A' || new.num, new.title,
            new.kind || ' ' || new.summary || ' ' || new.content_md || ' ' || COALESCE(new.repo_path, ''),
            new.updated_at_ms)
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_artifacts_fts_upd AFTER UPDATE OF kind, title, summary, content_md, repo_path, deleted_at_ms ON artifacts BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'artifact' AND entity_id = new.id AND new.deleted_at_ms IS NOT NULL;
    INSERT INTO search_documents(project_id, entity_kind, entity_id, code, title, body, updated_at_ms)
    SELECT new.project_id, 'artifact', new.id, 'A' || new.num, new.title,
           new.kind || ' ' || new.summary || ' ' || new.content_md || ' ' || COALESCE(new.repo_path, ''),
           new.updated_at_ms
    WHERE new.deleted_at_ms IS NULL
    ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
        code = excluded.code, title = excluded.title, body = excluded.body, updated_at_ms = excluded.updated_at_ms;
END;
CREATE TRIGGER trg_artifacts_fts_del AFTER DELETE ON artifacts BEGIN
    DELETE FROM search_documents WHERE entity_kind = 'artifact' AND entity_id = old.id;
END;
