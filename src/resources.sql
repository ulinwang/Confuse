CREATE TABLE IF NOT EXISTS resources(
    project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    kind TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL,
    created_ns INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(project,kind,id)
);
CREATE INDEX IF NOT EXISTS resource_lookup ON resources(project,kind,name,created_ns DESC);
CREATE UNIQUE INDEX IF NOT EXISTS dataset_names ON resources(project,name) WHERE kind='datasets';
CREATE TABLE IF NOT EXISTS dataset_item_history(
    project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    dataset TEXT NOT NULL, item TEXT NOT NULL, version_ms INTEGER NOT NULL,
    deleted INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(project,dataset,item,version_ms)
);
CREATE INDEX IF NOT EXISTS dataset_history_versions ON dataset_item_history(project,dataset,version_ms DESC);
CREATE INDEX IF NOT EXISTS experiment_item_trace ON resources(project,json_extract(data,'$.traceId'))
    WHERE kind='experiment-items';
CREATE INDEX IF NOT EXISTS dataset_item_source ON resources(
    project,json_extract(data,'$.sourceTraceId'),json_extract(data,'$.sourceObservationId'))
    WHERE kind='dataset-items';
CREATE INDEX IF NOT EXISTS dataset_history_source ON dataset_item_history(
    project,json_extract(data,'$.sourceTraceId'),json_extract(data,'$.sourceObservationId'));
INSERT OR IGNORE INTO dataset_item_history(project,dataset,item,version_ms,deleted,data)
    SELECT project,json_extract(data,'$.datasetId'),id,
        COALESCE(CAST(ROUND(unixepoch(json_extract(data,'$.updatedAt'),'subsec')*1000) AS INTEGER),
            created_ns/1000000),0,data
    FROM resources r WHERE kind='dataset-items' AND json_extract(data,'$.datasetId') IS NOT NULL
    AND NOT EXISTS(SELECT 1 FROM dataset_item_history h WHERE h.project=r.project AND h.item=r.id
        AND h.dataset=json_extract(r.data,'$.datasetId'));
CREATE TRIGGER IF NOT EXISTS dataset_item_created_history AFTER INSERT ON resources
WHEN new.kind='dataset-items'
BEGIN
    INSERT OR REPLACE INTO dataset_item_history(project,dataset,item,version_ms,deleted,data)
    VALUES(new.project,json_extract(new.data,'$.datasetId'),new.id,
        CAST(ROUND(unixepoch('subsec')*1000) AS INTEGER),0,new.data);
END;
CREATE TRIGGER IF NOT EXISTS dataset_item_updated_history AFTER UPDATE OF data ON resources
WHEN new.kind='dataset-items' AND old.data<>new.data
    AND NOT EXISTS(SELECT 1 FROM settings WHERE key='store:relocating-observation')
BEGIN
    INSERT OR REPLACE INTO dataset_item_history(project,dataset,item,version_ms,deleted,data)
    SELECT old.project,json_extract(old.data,'$.datasetId'),old.id,
        CAST(ROUND(unixepoch('subsec')*1000) AS INTEGER),1,old.data
    WHERE json_extract(old.data,'$.datasetId')<>json_extract(new.data,'$.datasetId');
    INSERT OR REPLACE INTO dataset_item_history(project,dataset,item,version_ms,deleted,data)
    VALUES(new.project,json_extract(new.data,'$.datasetId'),new.id,
        CAST(ROUND(unixepoch('subsec')*1000) AS INTEGER),0,new.data);
END;
CREATE TRIGGER IF NOT EXISTS dataset_item_deleted_history AFTER DELETE ON resources
WHEN old.kind='dataset-items' AND EXISTS(SELECT 1 FROM resources
    WHERE project=old.project AND kind='datasets' AND id=json_extract(old.data,'$.datasetId'))
BEGIN
    INSERT OR REPLACE INTO dataset_item_history(project,dataset,item,version_ms,deleted,data)
    VALUES(old.project,json_extract(old.data,'$.datasetId'),old.id,
        CAST(ROUND(unixepoch('subsec')*1000) AS INTEGER),1,old.data);
END;
CREATE TRIGGER IF NOT EXISTS dataset_drop_history AFTER DELETE ON resources
WHEN old.kind='datasets'
BEGIN
    DELETE FROM dataset_item_history WHERE project=old.project AND dataset=old.id;
END;
CREATE TABLE IF NOT EXISTS media(
    project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    id TEXT NOT NULL, trace TEXT, mime TEXT NOT NULL, size INTEGER NOT NULL,
    digest TEXT NOT NULL, grant TEXT NOT NULL, expires_ns INTEGER NOT NULL, uploaded_at TEXT, bytes BLOB,
    PRIMARY KEY(project,id)
);
CREATE TABLE IF NOT EXISTS media_trace_links(
    project TEXT NOT NULL, media_id TEXT NOT NULL, trace TEXT NOT NULL, observation TEXT NOT NULL,
    field TEXT NOT NULL,
    PRIMARY KEY(project,media_id,trace,observation,field),
    FOREIGN KEY(project,media_id) REFERENCES media(project,id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS media_trace_scope ON media_trace_links(project,trace,observation);
CREATE TABLE IF NOT EXISTS media_read_grants(
    grant TEXT PRIMARY KEY, project TEXT NOT NULL, media_id TEXT NOT NULL, expires_ns INTEGER NOT NULL,
    FOREIGN KEY(project,media_id) REFERENCES media(project,id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS media_grant_expiry ON media_read_grants(expires_ns);
CREATE TABLE IF NOT EXISTS batch_export_grants(
    grant TEXT PRIMARY KEY, project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    export TEXT NOT NULL, expires_ns INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS batch_export_grant_expiry ON batch_export_grants(expires_ns);
CREATE TRIGGER IF NOT EXISTS retain_media_linked_to_other_traces BEFORE DELETE ON traces
BEGIN
    DELETE FROM media_trace_links WHERE project=old.project AND trace=old.id;
    UPDATE media SET trace=(SELECT min(l.trace) FROM media_trace_links l
        WHERE l.project=old.project AND l.media_id=media.id)
    WHERE project=old.project AND trace=old.id AND EXISTS(
        SELECT 1 FROM media_trace_links l WHERE l.project=old.project AND l.media_id=media.id);
END;
CREATE TRIGGER IF NOT EXISTS delete_trace_media AFTER DELETE ON traces
BEGIN
    DELETE FROM media_trace_links WHERE project=old.project AND trace=old.id;
    UPDATE media SET trace=COALESCE((
        SELECT MIN(l.trace) FROM media_trace_links l
        JOIN traces t ON t.project=l.project AND t.id=l.trace
        WHERE l.project=media.project AND l.media_id=media.id
    ),old.id) WHERE project=old.project AND trace=old.id;
    DELETE FROM media WHERE project=old.project AND trace=old.id;
END;
