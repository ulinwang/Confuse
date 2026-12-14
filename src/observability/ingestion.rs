use crate::model::{Observation, Record, Trace};
use crate::store::{Store, decode};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};

impl Store {
    pub fn ingest(&self, project: &str, records: &[Record]) -> Result<()> {
        self.transaction(|tx| Self::write_records(tx, project, records))
    }

    pub(crate) fn write_records(tx: &Transaction, project: &str, records: &[Record]) -> Result<()> {
        for record in records {
            let mut trace = record.trace.clone();
            let old: Option<String> = tx
                .query_row(
                    "SELECT data FROM traces WHERE project=?1 AND id=?2",
                    params![project, trace.id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(old) = old {
                let existing: Trace = decode(&old)?;
                if existing.start_ns > 0
                    && (trace.start_ns == 0 || existing.start_ns < trace.start_ns)
                {
                    trace.start_ns = existing.start_ns;
                }
                trace.end_ns = trace.end_ns.max(existing.end_ns);
                trace.received_ns = trace.received_ns.max(existing.received_ns);
                if !record.root && !existing.name.is_empty() {
                    trace.name = existing.name;
                }
                trace.session_id = trace.session_id.or(existing.session_id);
                trace.user_id = trace.user_id.or(existing.user_id);
                trace.version = trace.version.or(existing.version);
                trace.release = trace.release.or(existing.release);
                if trace.environment == "default" {
                    trace.environment = existing.environment;
                }
                if trace.input.is_null() || (!record.root && !existing.input.is_null()) {
                    trace.input = existing.input;
                }
                if trace.output.is_null() || (!record.root && !existing.output.is_null()) {
                    trace.output = existing.output;
                }
                if trace.metadata.is_null() || (!record.root && !existing.metadata.is_null()) {
                    trace.metadata = existing.metadata;
                }
                if trace.tags.is_empty() {
                    trace.tags = existing.tags;
                }
            }
            tx.execute(
                "INSERT INTO traces(project, id, session, name, user_id, source, start_ns, received_ns, data)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
                 ON CONFLICT(project,id) DO UPDATE SET session=excluded.session,name=excluded.name,
                 user_id=excluded.user_id,source=excluded.source,start_ns=excluded.start_ns,
                 received_ns=excluded.received_ns,data=excluded.data",
                params![project,trace.id,trace.session_id,trace.name,trace.user_id,trace.source,
                    trace.start_ns,trace.received_ns,serde_json::to_string(&trace)?],
            )?;
            if let Some(obs) = &record.observation {
                Self::write_observation(tx, project, &trace.id, obs)?;
            }
        }
        Ok(())
    }

    pub(crate) fn write_observation(
        tx: &Transaction,
        project: &str,
        trace: &str,
        obs: &Observation,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO observations(project, trace, id, parent, kind, start_ns, data)
             VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(project,trace,id) DO UPDATE SET parent=excluded.parent,kind=excluded.kind,
             start_ns=excluded.start_ns,data=excluded.data",
            params![
                project,
                trace,
                obs.id,
                obs.parent_id,
                obs.kind,
                obs.start_ns,
                serde_json::to_string(obs)?
            ],
        )?;
        Ok(())
    }

    pub(crate) fn remove_moved_observation(
        tx: &Transaction,
        project: &str,
        from: (&str, &str),
        to: (&str, &str),
    ) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let (old_trace, old_id) = from;
        let (trace, id) = to;
        let move_params = params![project, old_trace, old_id, trace, id];
        tx.execute(
            "UPDATE observation_aliases SET trace=?4,id=?5
             WHERE project=?1 AND trace=?2 AND id=?3",
            move_params,
        )?;
        tx.execute(
            "INSERT INTO observation_aliases(project,old_trace,old_id,trace,id) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(project,old_id,old_trace) DO UPDATE SET trace=excluded.trace,id=excluded.id",
            move_params,
        )?;
        tx.execute(
            "UPDATE scores SET trace=?4,data=json_set(data,'$.traceId',?4,'$.observationId',?5)
             WHERE project=?1 AND trace=?2 AND json_extract(data,'$.observationId')=?3",
            move_params,
        )?;
        tx.execute(
            "UPDATE resources SET data=json_set(data,'$.traceId',?4,'$.observationId',?5)
             WHERE project=?1 AND kind='experiment-items'
               AND data->>'$.traceId'=?2 AND data->>'$.observationId'=?3",
            move_params,
        )?;
        tx.execute(
            "INSERT INTO media_trace_links(project,media_id,trace,observation,field)
             SELECT project,media_id,?4,?5,field FROM media_trace_links
             WHERE project=?1 AND trace=?2 AND observation=?3
             ON CONFLICT(project,media_id,trace,observation,field) DO NOTHING",
            move_params,
        )?;
        tx.execute(
            "DELETE FROM media_trace_links WHERE project=?1 AND trace=?2 AND observation=?3",
            params![project, old_trace, old_id],
        )?;
        Self::move_dataset_sources(tx, project, from, to)?;
        if old_trace == trace {
            tx.execute(
                "UPDATE observations SET parent=?4,data=json_set(data,'$.parent_id',?4)
                 WHERE project=?1 AND trace=?2 AND parent=?3",
                params![project, trace, old_id, id],
            )?;
        }
        tx.execute(
            "DELETE FROM observations WHERE project=?1 AND trace=?2 AND id=?3",
            params![project, old_trace, old_id],
        )?;
        if old_id != id {
            // ID-only resources can move when the qualified destinations agree.
            tx.execute(
                "UPDATE resources SET data=json_set(data,'$.objectId',?3)
                 WHERE project=?1 AND kind IN ('comments','annotation-items')
                   AND json_extract(data,'$.objectType')='OBSERVATION'
                   AND json_extract(data,'$.objectId')=?2
                   AND (SELECT count(*) FROM (
                       SELECT trace,id FROM observations WHERE project=?1 AND id=?2
                       UNION SELECT trace,id FROM observation_aliases WHERE project=?1 AND old_id=?2
                   ))=1
                   AND NOT EXISTS(SELECT 1 FROM scores WHERE project=?1 AND trace IS NOT NULL
                                  AND json_extract(data,'$.observationId')=?2)
                   AND NOT EXISTS(SELECT 1 FROM media_trace_links WHERE project=?1 AND observation=?2)
                   AND NOT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind='dataset-items'
                                  AND json_extract(data,'$.sourceObservationId')=?2)
                   AND NOT EXISTS(SELECT 1 FROM dataset_item_history WHERE project=?1
                                  AND json_extract(data,'$.sourceObservationId')=?2)",
                params![project, old_id, id],
            )?;
        }
        Ok(())
    }

    fn move_dataset_sources(
        tx: &Transaction,
        project: &str,
        (old_trace, old_id): (&str, &str),
        (trace, id): (&str, &str),
    ) -> Result<()> {
        let key = params![project, old_trace, old_id, trace, id];
        tx.execute(
            "UPDATE dataset_item_history SET data=json_set(data,'$.sourceTraceId',?4,'$.sourceObservationId',?5)
             WHERE project=?1 AND json_extract(data,'$.sourceTraceId')=?2
               AND json_extract(data,'$.sourceObservationId')=?3",
            key,
        )?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind='dataset-items'
                AND json_extract(data,'$.sourceTraceId')=?2 AND json_extract(data,'$.sourceObservationId')=?3)",
            params![project, old_trace, old_id],
            |row| row.get::<_, bool>(0),
        )? {
            // Suppress a dataset revision while repairing a source pointer.
            // This flag is scoped to the transaction holding the write lock.
            tx.execute(
                "INSERT INTO settings(key,value) VALUES('store:relocating-observation',1)",
                [],
            )?;
            tx.execute(
                "UPDATE resources SET data=json_set(data,'$.sourceTraceId',?4,'$.sourceObservationId',?5)
                 WHERE project=?1 AND kind='dataset-items' AND json_extract(data,'$.sourceTraceId')=?2
                   AND json_extract(data,'$.sourceObservationId')=?3",
                key,
            )?;
            tx.execute(
                "DELETE FROM settings WHERE key='store:relocating-observation'",
                [],
            )?;
        }
        Ok(())
    }

    pub(crate) fn prune_empty_agent_trace(
        tx: &Transaction,
        project: &str,
        trace: &str,
        synthetic_span: Option<&str>,
    ) -> Result<()> {
        tx.execute(
            "DELETE FROM traces WHERE project=?1 AND id=?2
             AND (?3 IS NULL OR (
                 json_extract(data,'$.input') IS NULL AND json_extract(data,'$.output') IS NULL
                 AND EXISTS (SELECT 1 FROM observations WHERE project=?1 AND trace=?2 AND id=?3
                             AND kind='SPAN' AND parent IS NULL)))
             AND NOT EXISTS (SELECT 1 FROM observations WHERE project=?1 AND trace=?2
                             AND (?3 IS NULL OR id<>?3))
             AND NOT EXISTS (SELECT 1 FROM scores WHERE project=?1 AND trace=?2)
             AND NOT EXISTS (SELECT 1 FROM resources WHERE project=?1 AND kind='comments'
                             AND json_extract(data,'$.objectType')='TRACE'
                             AND json_extract(data,'$.objectId')=?2)
             AND NOT EXISTS (SELECT 1 FROM resources WHERE project=?1 AND kind='annotation-items'
                             AND ((json_extract(data,'$.objectType')='TRACE'
                                   AND json_extract(data,'$.objectId')=?2)
                                  OR (json_extract(data,'$.objectId') IS NULL
                                      AND json_extract(data,'$.traceId')=?2)))
             AND NOT EXISTS (SELECT 1 FROM resources WHERE project=?1 AND kind='dataset-items'
                             AND json_extract(data,'$.sourceTraceId')=?2)
             AND NOT EXISTS (SELECT 1 FROM resources WHERE project=?1 AND kind='experiment-items'
                             AND json_extract(data,'$.traceId')=?2)
             AND NOT EXISTS (SELECT 1 FROM dataset_item_history WHERE project=?1
                             AND json_extract(data,'$.sourceTraceId')=?2)
             AND NOT EXISTS (SELECT 1 FROM media WHERE project=?1 AND trace=?2)
             AND NOT EXISTS (SELECT 1 FROM media_trace_links WHERE project=?1 AND trace=?2)",
            params![project, trace, synthetic_span],
        )?;
        Ok(())
    }
}
