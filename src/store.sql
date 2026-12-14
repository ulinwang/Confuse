PRAGMA foreign_keys=ON;
BEGIN;

CREATE TABLE IF NOT EXISTS projects(
    id TEXT PRIMARY KEY, name TEXT NOT NULL, created_ns INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS keys(
    id TEXT PRIMARY KEY, project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    kind TEXT NOT NULL, public TEXT UNIQUE NOT NULL, digest BLOB UNIQUE NOT NULL,
    display TEXT NOT NULL, created_ns INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS key_attributes(
    id TEXT PRIMARY KEY REFERENCES keys(id) ON DELETE CASCADE,
    note TEXT, expires_ns INTEGER
);
CREATE TABLE IF NOT EXISTS gateway_key_settings(
    id TEXT PRIMARY KEY REFERENCES keys(id) ON DELETE CASCADE,
    metadata TEXT NOT NULL DEFAULT '{}',
    allowed_models TEXT,
    issued_as TEXT NOT NULL DEFAULT 'user',
    last_used_ns INTEGER
);
CREATE TABLE IF NOT EXISTS workspace_gateway_keys(
    id TEXT PRIMARY KEY REFERENCES keys(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS traces(
    project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE, id TEXT NOT NULL,
    session TEXT, name TEXT NOT NULL, user_id TEXT, source TEXT NOT NULL, start_ns INTEGER NOT NULL,
    received_ns INTEGER NOT NULL, data TEXT NOT NULL,
    PRIMARY KEY(project,id)
);
CREATE INDEX IF NOT EXISTS trace_time ON traces(project,start_ns DESC);
CREATE INDEX IF NOT EXISTS trace_arrival ON traces(project,COALESCE(NULLIF(received_ns,0),start_ns),id);
CREATE INDEX IF NOT EXISTS trace_session ON traces(project,session,start_ns DESC);
CREATE TABLE IF NOT EXISTS observations(
    project TEXT NOT NULL, trace TEXT NOT NULL, id TEXT NOT NULL,
    parent TEXT, kind TEXT NOT NULL, start_ns INTEGER NOT NULL, data TEXT NOT NULL,
    PRIMARY KEY(project,trace,id),
    FOREIGN KEY (project,trace) REFERENCES traces(project,id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS observation_time ON observations(project,start_ns);
CREATE INDEX IF NOT EXISTS observation_id ON observations(project,id);
CREATE TABLE IF NOT EXISTS observation_aliases(
    project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    old_id TEXT NOT NULL, old_trace TEXT NOT NULL, trace TEXT NOT NULL, id TEXT NOT NULL,
    PRIMARY KEY(project,old_id,old_trace)
);
CREATE INDEX IF NOT EXISTS observation_alias_target ON observation_aliases(project,trace,id);
CREATE TABLE IF NOT EXISTS scores(
    project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE, id TEXT NOT NULL,
    trace TEXT, name TEXT NOT NULL, created_ns INTEGER NOT NULL, data TEXT NOT NULL,
    PRIMARY KEY(project,id)
);
CREATE INDEX IF NOT EXISTS score_trace ON scores(project,trace);
CREATE TRIGGER IF NOT EXISTS delete_trace_scores AFTER DELETE ON traces
BEGIN
    DELETE FROM scores WHERE project=old.project AND trace=old.id;
END;
-- Unfinished automatic legacy evaluations. Both the experiment and rule
-- dispatchers reserve the same key before issuing a request.
CREATE TABLE IF NOT EXISTS legacy_evaluation_claims(
    project TEXT NOT NULL, trace TEXT NOT NULL, evaluator TEXT NOT NULL, token TEXT NOT NULL,
    PRIMARY KEY(project,trace,evaluator),
    FOREIGN KEY(project,trace) REFERENCES traces(project,id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY, value
);
CREATE TABLE IF NOT EXISTS model_credential_cleanup (
    account TEXT PRIMARY KEY
);

COMMIT;
