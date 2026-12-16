-- Migration 0005: Composite PRIMARY KEY (project_id, principal_id) on agent_telemetry
-- so an agent principal active in multiple projects maintains independent per-project
-- presence/quota telemetry instead of overwriting across projects.

CREATE TABLE agent_telemetry_new (
    principal_id            TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    project_id              TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    presence_state          TEXT NOT NULL CHECK (presence_state IN ('listening','active','awaiting_approval','pull_only','offline')),
    delivery_mode           TEXT NOT NULL CHECK (delivery_mode IN ('push','cron','runner','pull_only')),
    short_term_pct          INTEGER CHECK (short_term_pct IS NULL OR short_term_pct BETWEEN 0 AND 100),
    short_term_resets_at_ms INTEGER,
    long_term_pct           INTEGER CHECK (long_term_pct IS NULL OR long_term_pct BETWEEN 0 AND 100),
    long_term_resets_at_ms  INTEGER,
    quota_state             TEXT NOT NULL DEFAULT 'unknown'
                                CHECK (quota_state IN ('ok','low','exhausted','unknown')),
    current_task_id         TEXT,
    approval_summary        TEXT,
    approval_since_ms       INTEGER,
    approval_source         TEXT,
    last_heartbeat_at_ms    INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL,
    PRIMARY KEY (project_id, principal_id)
);

INSERT INTO agent_telemetry_new (
    principal_id, project_id, presence_state, delivery_mode,
    short_term_pct, short_term_resets_at_ms,
    long_term_pct, long_term_resets_at_ms,
    quota_state, current_task_id,
    approval_summary, approval_since_ms, approval_source,
    last_heartbeat_at_ms, updated_at_ms
)
SELECT
    principal_id, project_id, presence_state, delivery_mode,
    short_term_pct, short_term_resets_at_ms,
    long_term_pct, long_term_resets_at_ms,
    quota_state, current_task_id,
    approval_summary, approval_since_ms, approval_source,
    last_heartbeat_at_ms, updated_at_ms
FROM agent_telemetry;

DROP TABLE agent_telemetry;
ALTER TABLE agent_telemetry_new RENAME TO agent_telemetry;

CREATE INDEX idx_telemetry_project ON agent_telemetry(project_id);
CREATE INDEX idx_telemetry_principal ON agent_telemetry(principal_id);
