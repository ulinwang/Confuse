use crate::{
    model::{Observation, Record, Trace, stable_id},
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const MIGRATION: &str = "agent:codex:turn-spans";

pub(super) fn turn_span_id(trace_id: &str) -> String {
    stable_id(&["codex", trace_id, "turn"], 8)
}

pub(super) fn restore_tool_ids(
    store: &Store,
    project: &str,
    session: &str,
    entry_turns: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    if entry_turns.is_empty() {
        return Ok(BTreeMap::new());
    }
    let calls = store.access(|conn| {
        let mut stmt = conn.prepare(
            "SELECT json_extract(o.data,'$.metadata.toolCallId'), o.id, o.trace
             FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
             WHERE t.project=?1 AND t.session=?2 AND t.source='Codex' AND o.kind='TOOL'
               AND json_type(o.data,'$.metadata.toolCallId')='text'
               AND json_extract(o.data,'$.metadata.toolResult') IS NOT 1
             ORDER BY o.start_ns,o.id",
        )?;
        Ok(stmt
            .query_map(params![project, format!("codex:{session}")], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    if calls.is_empty() {
        return Ok(BTreeMap::new());
    }
    // The cursor has raw entry IDs and turns. SQLite has hashed observation
    // IDs and the call ID carried by the rollout.
    let entries: BTreeMap<_, _> = entry_turns
        .iter()
        .map(|(id, turn)| (stable_id(&["codex", session, id], 8), (id, turn)))
        .collect();
    Ok(calls
        .into_iter()
        .filter_map(|(call, observation, trace)| {
            let (id, turn) = entries.get(&observation)?;
            (stable_id(&["codex", session, turn], 16) == trace).then(|| (call, (*id).clone()))
        })
        .collect())
}

pub(super) fn write_records(tx: &Transaction, project: &str, records: &[Record]) -> Result<()> {
    Store::write_records(tx, project, records)?;
    let trace_ids: BTreeSet<_> = records.iter().map(|record| &record.trace.id).collect();
    for trace_id in trace_ids {
        write_turn_span(tx, project, trace_id)?;
    }
    for result in records
        .iter()
        .filter_map(|record| record.observation.as_ref())
        .filter(|obs| obs.metadata["toolResult"] == true)
    {
        let span = turn_span_id(&result.trace_id);
        let parent = tool_parent(tx, project, &span, result)?;
        if result.parent_id.as_deref() != Some(&parent) {
            let mut result = result.clone();
            result.parent_id = Some(parent);
            Store::write_observation(tx, project, &result.trace_id, &result)?;
        }
    }
    Ok(())
}

pub(crate) fn migrate_turn_spans(store: &Store) -> Result<()> {
    store.transaction(|tx| {
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
            [MIGRATION],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let mut stmt = tx.prepare(
            "SELECT project,id FROM traces WHERE source='Codex' AND substr(session,1,6)='codex:'",
        )?;
        let traces = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (project, trace_id) in traces {
            let span = turn_span_id(&trace_id);
            let mut stmt =
                tx.prepare("SELECT data FROM observations WHERE project=?1 AND trace=?2")?;
            let observations = stmt
                .query_map(params![project, trace_id], |row| row.get::<_, String>(0))?
                .map(|row| decode::<Observation>(&row?))
                .collect::<Result<Vec<_>>>()?;
            let (results, other): (Vec<_>, Vec<_>) = observations
                .into_iter()
                .filter(|obs| obs.id != span)
                .partition(|obs| obs.kind == "TOOL" && obs.parent_id.is_some());
            for mut obs in other {
                obs.parent_id = Some(span.clone());
                Store::write_observation(tx, &project, &trace_id, &obs)?;
            }
            for mut result in results {
                result.parent_id = Some(tool_parent(tx, &project, &span, &result)?);
                if let Some(metadata) = result.metadata.as_object_mut() {
                    metadata.insert("toolResult".to_owned(), json!(true));
                }
                Store::write_observation(tx, &project, &trace_id, &result)?;
            }
            write_turn_span(tx, &project, &trace_id)?;
        }
        tx.execute("INSERT INTO settings(key,value) VALUES(?1,1)", [MIGRATION])?;
        Ok(())
    })
}

fn tool_parent(
    tx: &Transaction,
    project: &str,
    span: &str,
    result: &Observation,
) -> Result<String> {
    let Some(call) = result.metadata["toolCallId"].as_str() else {
        return Ok(span.to_owned());
    };
    // Prefer the recorded call ID. Older cursors and observations can only
    // identify the call by the toolCallId saved on both rows.
    Ok(tx
        .query_row(
            "SELECT id FROM observations
             WHERE project=?1 AND trace=?2 AND parent=?3 AND kind='TOOL'
               AND json_extract(data,'$.metadata.toolCallId')=?4
               AND json_extract(data,'$.metadata.toolResult') IS NOT 1 AND id<>?5
             ORDER BY id=COALESCE(?6,'') DESC,start_ns DESC,id LIMIT 1",
            params![
                project,
                result.trace_id,
                span,
                call,
                result.id,
                result.parent_id
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| span.to_owned()))
}

fn write_turn_span(tx: &Transaction, project: &str, trace_id: &str) -> Result<()> {
    let data: String = tx.query_row(
        "SELECT data FROM traces WHERE project=?1 AND id=?2",
        params![project, trace_id],
        |row| row.get::<_, String>(0),
    )?;
    let trace: Trace = decode(&data)?;
    Store::write_observation(
        tx,
        project,
        trace_id,
        &Observation {
            id: turn_span_id(trace_id),
            trace_id: trace.id,
            kind: "SPAN".to_owned(),
            name: "Codex turn".to_owned(),
            level: "DEFAULT".to_owned(),
            environment: trace.environment,
            input: trace.input,
            output: trace.output,
            start_ns: trace.start_ns,
            end_ns: trace.end_ns,
            ..Default::default()
        },
    )
}
