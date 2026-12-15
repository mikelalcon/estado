-- Estado v2 Phase 2 Migration (0002):
-- Principals RBAC/metadata, Credentials, OAuth/Passkey/QR/Device flows,
-- Project Memberships & BYOA Agents, Ephemeral Telemetry, Participants, and Calm 3-Tier Inboxes.

ALTER TABLE principals ADD COLUMN server_role TEXT NOT NULL DEFAULT 'user'
    CHECK (server_role IN ('admin', 'user'));
ALTER TABLE principals ADD COLUMN avatar_url TEXT;
ALTER TABLE principals ADD COLUMN tool TEXT;

ALTER TABLE projects ADD COLUMN last_patrol_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN last_patrol_at_ms INTEGER;

CREATE TABLE project_memberships (
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    principal_id  TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    role          TEXT NOT NULL CHECK (role IN ('project_admin', 'member', 'viewer')),
    added_by      TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, principal_id)
);
CREATE INDEX idx_memberships_principal ON project_memberships(principal_id);

CREATE TABLE project_agents (
    project_id           TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    principal_id         TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    owner_principal_id   TEXT REFERENCES principals(id) ON DELETE SET NULL,
    tool                 TEXT,
    role_profile         TEXT NOT NULL DEFAULT 'worker'
                             CHECK (role_profile IN ('coordinator','worker','reviewer','analyst','generalist')),
    is_coordinator       INTEGER NOT NULL DEFAULT 0 CHECK (is_coordinator IN (0, 1)),
    pool_mode            TEXT NOT NULL DEFAULT 'owner_pool'
                             CHECK (pool_mode IN ('manual','owner_pool','shared_pool')),
    max_concurrent_tasks INTEGER NOT NULL DEFAULT 1 CHECK (max_concurrent_tasks >= 1),
    min_quota_pct        INTEGER CHECK (min_quota_pct IS NULL OR min_quota_pct BETWEEN 0 AND 100),
    capabilities_json    TEXT NOT NULL DEFAULT '[]',
    delivery_mode        TEXT NOT NULL DEFAULT 'push'
                             CHECK (delivery_mode IN ('push','cron','runner','pull_only')),
    session_id           TEXT,
    worktree_path        TEXT,
    active               INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    joined_at_ms         INTEGER NOT NULL,
    left_at_ms           INTEGER,
    PRIMARY KEY (project_id, principal_id)
);
CREATE UNIQUE INDEX idx_project_single_coordinator
    ON project_agents(project_id) WHERE is_coordinator = 1 AND active = 1;
CREATE UNIQUE INDEX idx_project_agent_session
    ON project_agents(project_id, owner_principal_id, session_id)
    WHERE session_id IS NOT NULL AND active = 1;

CREATE TABLE external_identities (
    id               TEXT PRIMARY KEY,
    principal_id     TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    provider         TEXT NOT NULL CHECK (provider IN ('github','google','oidc','linear','email')),
    external_user_id TEXT NOT NULL,
    external_handle  TEXT,
    email            TEXT,
    verified         INTEGER NOT NULL DEFAULT 1 CHECK (verified IN (0, 1)),
    linked_at_ms     INTEGER NOT NULL,
    UNIQUE (provider, external_user_id)
);
CREATE INDEX idx_ext_identities_principal ON external_identities(principal_id);

CREATE TABLE passkey_credentials (
    credential_id   BLOB PRIMARY KEY,
    principal_id    TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    passkey_json    TEXT NOT NULL,
    sign_count      INTEGER NOT NULL DEFAULT 0,
    created_at_ms   INTEGER NOT NULL,
    last_used_at_ms INTEGER
);
CREATE INDEX idx_passkeys_principal ON passkey_credentials(principal_id);

CREATE TABLE credentials (
    id                     TEXT PRIMARY KEY,
    principal_id           TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    owner_principal_id     TEXT REFERENCES principals(id) ON DELETE SET NULL,
    kind                   TEXT NOT NULL CHECK (kind IN (
                               'local_auto','web_session','user_device',
                               'agent_session','agent_pat','subagent_ro'
                           )),
    token_prefix           TEXT NOT NULL,
    token_hash             BLOB NOT NULL UNIQUE,
    name                   TEXT NOT NULL,
    scopes_json            TEXT NOT NULL,
    project_id             TEXT REFERENCES projects(id) ON DELETE CASCADE,
    session_id             TEXT,
    parent_session_id      TEXT,
    sliding_ttl_secs       INTEGER NOT NULL,
    idle_expires_at_ms     INTEGER NOT NULL,
    absolute_expires_at_ms INTEGER NOT NULL,
    last_used_at_ms        INTEGER,
    revoked_at_ms          INTEGER,
    revoked_by             TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms          INTEGER NOT NULL
);
CREATE INDEX idx_credentials_principal ON credentials(principal_id);

CREATE TABLE pairing_codes (
    code_hash          BLOB PRIMARY KEY,
    principal_id       TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    created_by_cred_id TEXT NOT NULL REFERENCES credentials(id) ON DELETE CASCADE,
    device_name        TEXT,
    expires_at_ms      INTEGER NOT NULL,
    consumed_at_ms     INTEGER,
    created_at_ms      INTEGER NOT NULL
);

CREATE TABLE invites (
    id               TEXT PRIMARY KEY,
    token_hash       BLOB NOT NULL UNIQUE,
    server_role      TEXT NOT NULL DEFAULT 'user' CHECK (server_role IN ('admin','user')),
    project_id       TEXT REFERENCES projects(id) ON DELETE CASCADE,
    project_role     TEXT CHECK (project_role IS NULL OR project_role IN ('project_admin','member','viewer')),
    suggested_handle TEXT,
    email_hint       TEXT,
    created_by       TEXT NOT NULL REFERENCES principals(id),
    expires_at_ms    INTEGER NOT NULL,
    consumed_at_ms   INTEGER,
    consumed_by      TEXT REFERENCES principals(id),
    created_at_ms    INTEGER NOT NULL
);

CREATE TABLE device_codes (
    device_code_hash BLOB PRIMARY KEY,
    user_code        TEXT NOT NULL UNIQUE,
    client_name      TEXT NOT NULL,
    scopes_json      TEXT NOT NULL,
    status           TEXT NOT NULL CHECK (status IN ('pending','approved','denied','consumed','expired')),
    principal_id     TEXT REFERENCES principals(id),
    interval_secs    INTEGER NOT NULL DEFAULT 5,
    last_polled_at_ms INTEGER,
    expires_at_ms    INTEGER NOT NULL,
    created_at_ms    INTEGER NOT NULL
);

CREATE TABLE oauth_states (
    state_hash        BLOB PRIMARY KEY,
    provider          TEXT NOT NULL,
    pkce_verifier     TEXT NOT NULL,
    nonce             TEXT,
    invite_id         TEXT REFERENCES invites(id) ON DELETE SET NULL,
    link_principal_id TEXT REFERENCES principals(id) ON DELETE SET NULL,
    redirect_to       TEXT,
    expires_at_ms     INTEGER NOT NULL
);

CREATE TABLE entity_participants (
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    entity_kind   TEXT NOT NULL CHECK (entity_kind IN ('milestone','epic','task','question','decision')),
    entity_id     TEXT NOT NULL,
    principal_id  TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    role          TEXT NOT NULL CHECK (role IN ('assignee','reviewer','approver','watcher')),
    added_by      TEXT REFERENCES principals(id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, entity_kind, entity_id, principal_id, role)
);

-- Ephemeral agent telemetry (strictly outside permanent `events` log)
CREATE TABLE agent_telemetry (
    principal_id            TEXT PRIMARY KEY REFERENCES principals(id) ON DELETE CASCADE,
    project_id              TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    presence_state          TEXT NOT NULL CHECK (presence_state IN ('listening','active','pull_only','offline')),
    delivery_mode           TEXT NOT NULL CHECK (delivery_mode IN ('push','cron','runner','pull_only')),
    short_term_pct          INTEGER CHECK (short_term_pct IS NULL OR short_term_pct BETWEEN 0 AND 100),
    short_term_resets_at_ms INTEGER,
    long_term_pct           INTEGER CHECK (long_term_pct IS NULL OR long_term_pct BETWEEN 0 AND 100),
    long_term_resets_at_ms  INTEGER,
    quota_state             TEXT NOT NULL DEFAULT 'unknown'
                                CHECK (quota_state IN ('ok','low','exhausted','unknown')),
    current_task_id         TEXT,
    last_heartbeat_at_ms    INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL
);
CREATE INDEX idx_telemetry_project ON agent_telemetry(project_id);

-- Per-principal calm 3-tier inboxes (humans & thread-scoped agents)
CREATE TABLE inbox_items (
    id                     TEXT PRIMARY KEY,
    project_id             TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    recipient_principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
    tier                   TEXT NOT NULL CHECK (tier IN ('blocking','ready_fyi','background')),
    kind                   TEXT NOT NULL,
    entity_kind            TEXT CHECK (entity_kind IS NULL OR entity_kind IN ('milestone','epic','task','question','decision')),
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
CREATE INDEX idx_inbox_open ON inbox_items(recipient_principal_id, tier, created_at_ms)
    WHERE acked_at_ms IS NULL;
CREATE UNIQUE INDEX idx_inbox_dedupe ON inbox_items(recipient_principal_id, dedupe_key)
    WHERE dedupe_key IS NOT NULL AND acked_at_ms IS NULL;
