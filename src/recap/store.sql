BEGIN;
CREATE TABLE IF NOT EXISTS recap_settings (
    project TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    provider TEXT NOT NULL, last_success_ns INTEGER, next_weekly_ns INTEGER
);
CREATE INDEX IF NOT EXISTS recap_due ON recap_settings(next_weekly_ns,project) WHERE next_weekly_ns IS NOT NULL;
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

CREATE TABLE IF NOT EXISTS recap_dirty_projects (
    project TEXT PRIMARY KEY REFERENCES recap_settings(project) ON DELETE CASCADE,
    group_generation BLOB,
    cards_revision TEXT
);
CREATE TABLE IF NOT EXISTS recap_dirty_traces (
    project TEXT NOT NULL, trace TEXT NOT NULL, generation BLOB NOT NULL DEFAULT (randomblob(16)),
    PRIMARY KEY(project,trace),
    FOREIGN KEY(project,trace) REFERENCES traces(project,id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS recap_session_order ON traces(project,session,source,start_ns,id)
    WHERE session IS NOT NULL;

-- A trace contributes its own evidence and the followup for the previous
-- trace in the same source and session. The generation also protects edits
-- made while a run is waiting for the model.
CREATE TRIGGER IF NOT EXISTS recap_trace_added AFTER INSERT ON traces
WHEN EXISTS(SELECT 1 FROM recap_dirty_projects WHERE project=new.project)
BEGIN
    INSERT INTO recap_dirty_traces(project,trace) VALUES(new.project,new.id)
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
    INSERT INTO recap_dirty_traces(project,trace)
    SELECT t.project,t.id FROM traces t
    WHERE t.project=new.project AND t.session=new.session AND t.source=new.source
       AND (t.start_ns,t.id)<(new.start_ns,new.id)
    ORDER BY t.start_ns DESC,t.id DESC LIMIT 1
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
END;

CREATE TRIGGER IF NOT EXISTS recap_trace_evidence_updated AFTER UPDATE ON traces
WHEN EXISTS(SELECT 1 FROM recap_dirty_projects WHERE project=new.project)
    AND (old.session IS NOT new.session OR old.source IS NOT new.source OR old.start_ns IS NOT new.start_ns
         OR (old.data->'$.input') IS NOT (new.data->'$.input')
         OR (old.data->'$.output') IS NOT (new.data->'$.output'))
BEGIN
    INSERT INTO recap_dirty_traces(project,trace) VALUES(new.project,new.id)
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
END;

CREATE TRIGGER IF NOT EXISTS recap_trace_followup_updated AFTER UPDATE ON traces
WHEN EXISTS(SELECT 1 FROM recap_dirty_projects WHERE project=new.project)
    AND (old.session IS NOT new.session OR old.source IS NOT new.source OR old.start_ns IS NOT new.start_ns
         OR (old.data->'$.input') IS NOT (new.data->'$.input'))
BEGIN
    INSERT INTO recap_dirty_traces(project,trace)
    SELECT t.project,t.id FROM traces t
    WHERE t.project=old.project AND t.session=old.session AND t.source=old.source AND t.id<>new.id
       AND (t.start_ns,t.id)<(old.start_ns,old.id)
    ORDER BY t.start_ns DESC,t.id DESC LIMIT 1
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
    INSERT INTO recap_dirty_traces(project,trace)
    SELECT t.project,t.id FROM traces t
    WHERE t.project=new.project AND t.session=new.session AND t.source=new.source
       AND (t.start_ns,t.id)<(new.start_ns,new.id)
    ORDER BY t.start_ns DESC,t.id DESC LIMIT 1
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
END;

CREATE TRIGGER IF NOT EXISTS recap_trace_deleted AFTER DELETE ON traces
WHEN EXISTS(SELECT 1 FROM recap_dirty_projects WHERE project=old.project)
BEGIN
    INSERT INTO recap_dirty_traces(project,trace)
    SELECT t.project,t.id FROM traces t
    WHERE t.project=old.project AND t.session=old.session AND t.source=old.source
       AND (t.start_ns,t.id)<(old.start_ns,old.id)
    ORDER BY t.start_ns DESC,t.id DESC LIMIT 1
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
END;

CREATE TRIGGER IF NOT EXISTS recap_observation_added AFTER INSERT ON observations
WHEN EXISTS(SELECT 1 FROM recap_dirty_projects WHERE project=new.project)
BEGIN
    INSERT INTO recap_dirty_traces(project,trace) VALUES(new.project,new.trace)
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
END;

CREATE TRIGGER IF NOT EXISTS recap_observation_updated AFTER UPDATE ON observations
WHEN (old.project,old.trace,old.id,old.start_ns,old.kind,old.data)
    IS NOT (new.project,new.trace,new.id,new.start_ns,new.kind,new.data)
BEGIN
    INSERT INTO recap_dirty_traces(project,trace)
    SELECT t.project,t.id FROM traces t
    WHERE (t.project,t.id) IN (VALUES(old.project,old.trace),(new.project,new.trace))
       AND EXISTS(SELECT 1 FROM recap_dirty_projects WHERE project=t.project)
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
END;

CREATE TRIGGER IF NOT EXISTS recap_observation_deleted AFTER DELETE ON observations
WHEN EXISTS(SELECT 1 FROM recap_dirty_projects WHERE project=old.project)
BEGIN
    INSERT INTO recap_dirty_traces(project,trace)
    SELECT project,id FROM traces WHERE project=old.project AND id=old.trace
    ON CONFLICT(project,trace) DO UPDATE SET generation=excluded.generation;
END;

CREATE TRIGGER IF NOT EXISTS recap_summary_deleted AFTER DELETE ON recap_summaries
BEGIN
    UPDATE recap_dirty_projects SET group_generation=randomblob(16) WHERE project=old.project;
END;
COMMIT;
