BEGIN;
CREATE TABLE IF NOT EXISTS recap_settings (
    project TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    provider TEXT NOT NULL, last_success_ns INTEGER, next_weekly_ns INTEGER
);
CREATE TABLE IF NOT EXISTS recap_runs (
    project TEXT NOT NULL REFERENCES recap_settings(project) ON DELETE CASCADE,
    id TEXT NOT NULL, provider TEXT NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL,
    queued_ns INTEGER NOT NULL, started_ns INTEGER, finished_ns INTEGER, claim TEXT,
    total INTEGER NOT NULL DEFAULT 0, checked INTEGER NOT NULL DEFAULT 0,
    analyzed INTEGER NOT NULL DEFAULT 0, cards_created INTEGER NOT NULL DEFAULT 0, error TEXT,
    PRIMARY KEY(project,id)
);
CREATE UNIQUE INDEX IF NOT EXISTS recap_active_run ON recap_runs(project)
    WHERE status IN ('queued','running');
CREATE INDEX IF NOT EXISTS recap_run_history ON recap_runs(project,queued_ns DESC);
CREATE TABLE IF NOT EXISTS recap_run_models (
    project TEXT NOT NULL, run TEXT NOT NULL, name TEXT NOT NULL, model TEXT NOT NULL,
    PRIMARY KEY(project,run),
    FOREIGN KEY(project,run) REFERENCES recap_runs(project,id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS recap_run_traces (
    project TEXT NOT NULL, run TEXT NOT NULL, trace TEXT NOT NULL,
    fingerprint TEXT, signals TEXT,
    PRIMARY KEY(project,run,trace),
    FOREIGN KEY(project,run) REFERENCES recap_runs(project,id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS recap_unchecked_traces ON recap_run_traces(project,run,trace)
    WHERE fingerprint IS NULL;
CREATE TABLE IF NOT EXISTS recap_extractions (
    project TEXT NOT NULL, trace TEXT NOT NULL, input_hash TEXT NOT NULL, signals TEXT NOT NULL,
    PRIMARY KEY(project,trace),
    FOREIGN KEY(project,trace) REFERENCES traces(project,id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS recap_summaries (
    project TEXT NOT NULL, trace TEXT NOT NULL, fingerprint TEXT NOT NULL, signals TEXT NOT NULL,
    PRIMARY KEY(project,trace),
    FOREIGN KEY(project,trace) REFERENCES traces(project,id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS recap_cards (
    project TEXT NOT NULL REFERENCES recap_settings(project) ON DELETE CASCADE,
    id TEXT NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL, data TEXT NOT NULL,
    asset TEXT, created_ns INTEGER NOT NULL, decided_ns INTEGER,
    PRIMARY KEY(project,id)
);
CREATE INDEX IF NOT EXISTS recap_review_order ON recap_cards(project,status,created_ns DESC,id);
COMMIT;
