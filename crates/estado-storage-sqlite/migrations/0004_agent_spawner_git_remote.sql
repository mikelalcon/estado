-- Estado v2 Migration 0004:
-- 1. Add `git_remote` to `projects` for zero-config repo discovery.
-- 2. Extend `device_codes` with `grant_kind`, `action_hint`, and `policy_json`.
-- 3. Rebuild `credentials` to allow `'agent_spawner'` in `kind` CHECK constraint
--    and add `parent_credential_id` + `policy_json` columns with parent index.

ALTER TABLE projects ADD COLUMN git_remote TEXT;

ALTER TABLE device_codes ADD COLUMN grant_kind TEXT NOT NULL DEFAULT 'user_device';
ALTER TABLE device_codes ADD COLUMN action_hint TEXT;
ALTER TABLE device_codes ADD COLUMN policy_json TEXT;

CREATE TABLE credentials_v4 (
    id                     TEXT PRIMARY KEY,
    principal_id           TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    owner_principal_id     TEXT REFERENCES principals(id) ON DELETE SET NULL,
    kind                   TEXT NOT NULL CHECK (kind IN (
                               'local_auto','web_session','user_device',
                               'agent_spawner','agent_session','agent_pat','subagent_ro'
                           )),
    token_prefix           TEXT NOT NULL,
    token_hash             BLOB NOT NULL UNIQUE,
    name                   TEXT NOT NULL,
    scopes_json            TEXT NOT NULL,
    project_id             TEXT REFERENCES projects(id) ON DELETE CASCADE,
    session_id             TEXT,
    parent_session_id      TEXT,
    parent_credential_id   TEXT,
    policy_json            TEXT,
    sliding_ttl_secs       INTEGER NOT NULL,
    idle_expires_at_ms     INTEGER NOT NULL,
    absolute_expires_at_ms INTEGER NOT NULL,
    last_used_at_ms        INTEGER,
    revoked_at_ms          INTEGER,
    revoked_by             TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms          INTEGER NOT NULL
);

INSERT INTO credentials_v4 (
    id, principal_id, owner_principal_id, kind, token_prefix, token_hash,
    name, scopes_json, project_id, session_id, parent_session_id,
    parent_credential_id, policy_json,
    sliding_ttl_secs, idle_expires_at_ms, absolute_expires_at_ms,
    last_used_at_ms, revoked_at_ms, revoked_by, created_at_ms
)
SELECT
    id, principal_id, owner_principal_id, kind, token_prefix, token_hash,
    name, scopes_json, project_id, session_id, parent_session_id,
    NULL, NULL,
    sliding_ttl_secs, idle_expires_at_ms, absolute_expires_at_ms,
    last_used_at_ms, revoked_at_ms, revoked_by, created_at_ms
FROM credentials;

DROP TABLE credentials;
ALTER TABLE credentials_v4 RENAME TO credentials;

CREATE INDEX idx_credentials_principal ON credentials(principal_id);
CREATE INDEX idx_credentials_parent ON credentials(parent_credential_id);
