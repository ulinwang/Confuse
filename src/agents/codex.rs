use crate::{
    model::{Observation, Record, Trace, stable_id},
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const MIGRATION: &str = "agent:codex:turn-spans";
const MIGRATION_VERSION: i64 = 4;

struct StoredTool {
    trace: String,
    id: String,
    parent: Option<String>,
    call_id: Option<String>,
}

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
    let calls =
        store.access(|conn| stored_tools(conn, project, &format!("codex:{session}"), false))?;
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
        .filter_map(|call| {
            let (id, turn) = entries.get(&call.id)?;
            let call_id = call.call_id?;
            (stable_id(&["codex", session, turn], 16) == call.trace)
                .then(|| (call_id, (*id).clone()))
        })
        .collect())
}

fn stored_tools(
    conn: &Connection,
    project: &str,
    session: &str,
    results: bool,
) -> Result<Vec<StoredTool>> {
    let mut stmt = conn.prepare(
        "SELECT o.trace,o.id,o.parent,
            CASE WHEN json_type(o.data,'$.metadata.toolCallId')='text'
                 THEN json_extract(o.data,'$.metadata.toolCallId') END
         FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
         WHERE t.project=?1 AND t.session=?2 AND t.source='Codex' AND o.kind='TOOL'
           AND (json_extract(o.data,'$.metadata.toolResult') IS 1)=?3
           AND (?3 OR json_type(o.data,'$.metadata.toolCallId')='text')
         ORDER BY o.start_ns,o.id,o.trace",
    )?;
    Ok(stmt
        .query_map(params![project, session, results], |row| {
            Ok(StoredTool {
                trace: row.get(0)?,
                id: row.get(1)?,
                parent: row.get(2)?,
                call_id: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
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
        let version: i64 = tx
            .query_row(
                "SELECT value FROM settings WHERE key=?1",
                [MIGRATION],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default();
        if version >= MIGRATION_VERSION {
            return Ok(());
        }
        if version < 2 {
            if version == 0 {
                migrate_roots(tx)?;
            }
            let mut stmt = tx.prepare(
                "SELECT DISTINCT project,session FROM traces
                 WHERE source='Codex' AND substr(session,1,6)='codex:'",
            )?;
            let sessions = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (project, session) in sessions {
                repair_tool_results(tx, &project, &session)?;
            }
        } else {
            for (project, trace) in codex_traces(tx)? {
                if version == 2 {
                    // Version 2 moved results without updating the start of either turn.
                    refresh_turn_bounds(tx, &project, &trace)?;
                } else {
                    remove_empty_turn(tx, &project, &trace)?;
                }
            }
        }
        tx.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![MIGRATION, MIGRATION_VERSION],
        )?;
        Ok(())
    })
}

fn codex_traces(tx: &Transaction) -> Result<Vec<(String, String)>> {
    let mut stmt = tx.prepare(
        "SELECT project,id FROM traces WHERE source='Codex' AND substr(session,1,6)='codex:'",
    )?;
    Ok(stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn migrate_roots(tx: &Transaction) -> Result<()> {
    for (project, trace_id) in codex_traces(tx)? {
        let span = turn_span_id(&trace_id);
        let mut stmt =
            tx.prepare("SELECT data FROM observations WHERE project=?1 AND trace=?2 AND id<>?3")?;
        let observations = stmt
            .query_map(params![project, trace_id, span], |row| {
                row.get::<_, String>(0)
            })?
            .map(|row| decode::<Observation>(&row?))
            .collect::<Result<Vec<_>>>()?;
        for mut obs in observations {
            if obs.kind == "TOOL"
                && obs.parent_id.is_some()
                && let Some(metadata) = obs.metadata.as_object_mut()
            {
                // Preserve the old parent ID until calls from all turns are available.
                metadata.insert("toolResult".to_owned(), json!(true));
            } else {
                obs.parent_id = Some(span.clone());
            }
            Store::write_observation(tx, &project, &trace_id, &obs)?;
        }
        write_turn_span(tx, &project, &trace_id)?;
    }
    Ok(())
}

fn repair_tool_results(tx: &Transaction, project: &str, session: &str) -> Result<()> {
    let results = stored_tools(tx, project, session, true)?;
    if results.is_empty() {
        return Ok(());
    }
    let mut calls = BTreeMap::<String, Vec<StoredTool>>::new();
    for mut call in stored_tools(tx, project, session, false)? {
        if let Some(call_id) = call.call_id.take() {
            calls.entry(call_id).or_default().push(call);
        }
    }
    let mut touched = BTreeSet::new();
    for result in results {
        let call = result
            .call_id
            .as_deref()
            .and_then(|call_id| calls.get(call_id))
            .and_then(|matches| match_tool_call(matches, &result));
        let trace = call.map_or(result.trace.as_str(), |call| call.trace.as_str());
        let parent = call.map_or_else(|| turn_span_id(trace), |call| call.id.clone());
        if trace == result.trace && result.parent.as_deref() == Some(&parent) {
            continue;
        }
        let raw: String = tx.query_row(
            "SELECT data FROM observations WHERE project=?1 AND trace=?2 AND id=?3",
            params![project, result.trace, result.id],
            |row| row.get(0),
        )?;
        let mut obs: Observation = decode(&raw)?;
        obs.trace_id = trace.to_owned();
        obs.parent_id = Some(parent);
        if trace == result.trace {
            Store::write_observation(tx, project, trace, &obs)?;
        } else if move_tool_result(tx, project, &result.trace, &obs)? {
            touched.insert(result.trace);
            touched.insert(obs.trace_id);
        } else {
            obs.trace_id = result.trace;
            obs.parent_id = Some(turn_span_id(&obs.trace_id));
            Store::write_observation(tx, project, &obs.trace_id, &obs)?;
        }
    }
    for trace in touched {
        refresh_turn_bounds(tx, project, &trace)?;
    }
    Ok(())
}

fn refresh_turn_bounds(tx: &Transaction, project: &str, trace: &str) -> Result<()> {
    let (start, end): (Option<i64>, Option<i64>) = tx.query_row(
        "SELECT MIN(start_ns),MAX(json_extract(data,'$.end_ns')) FROM observations
         WHERE project=?1 AND trace=?2 AND id<>?3",
        params![project, trace, turn_span_id(trace)],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let Some(start) = start else {
        return remove_empty_turn(tx, project, trace);
    };
    let end = end.unwrap_or(start).max(start);
    let changed = tx.execute(
        "UPDATE traces SET start_ns=?3,data=json_set(data,'$.start_ns',?3,'$.end_ns',?4)
         WHERE project=?1 AND id=?2 AND (start_ns<>?3 OR json_extract(data,'$.start_ns') IS NOT ?3
           OR json_extract(data,'$.end_ns') IS NOT ?4)",
        params![project, trace, start, end],
    )?;
    if changed > 0 {
        write_turn_span(tx, project, trace)?;
    }
    Ok(())
}

fn remove_empty_turn(tx: &Transaction, project: &str, trace: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM traces WHERE project=?1 AND id=?2
         AND json_extract(data,'$.input') IS NULL AND json_extract(data,'$.output') IS NULL
         AND EXISTS (SELECT 1 FROM observations WHERE project=?1 AND trace=?2 AND id=?3
                     AND kind='SPAN' AND parent IS NULL)
         AND NOT EXISTS (SELECT 1 FROM observations WHERE project=?1 AND trace=?2 AND id<>?3)
         AND NOT EXISTS (SELECT 1 FROM scores WHERE project=?1 AND trace=?2)
         AND NOT EXISTS (SELECT 1 FROM resources WHERE project=?1 AND kind='comments'
                         AND json_extract(data,'$.objectType')='TRACE'
                         AND json_extract(data,'$.objectId')=?2)",
        params![project, trace, turn_span_id(trace)],
    )?;
    Ok(())
}

fn match_tool_call<'a>(calls: &'a [StoredTool], result: &StoredTool) -> Option<&'a StoredTool> {
    // A cross-turn match needs an unambiguous call ID or an exact parent.
    let exact = |call: &&StoredTool| result.parent.as_deref() == Some(&call.id);
    let mut local = calls.iter().rev().filter(|call| call.trace == result.trace);
    local
        .clone()
        .find(exact)
        .or_else(|| {
            let mut exact = calls.iter().filter(exact);
            exact.next().filter(|_| exact.next().is_none())
        })
        .or_else(|| local.next())
        .or(match calls {
            [call] => Some(call),
            _ => None,
        })
}

fn move_tool_result(
    tx: &Transaction,
    project: &str,
    old_trace: &str,
    obs: &Observation,
) -> Result<bool> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT data FROM observations WHERE project=?1 AND trace=?2 AND id=?3",
            params![project, obs.trace_id, obs.id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(raw) = existing {
        let existing: Observation = decode(&raw)?;
        if existing.kind != "TOOL"
            || existing.metadata["toolResult"] != true
            || existing.metadata["toolCallId"] != obs.metadata["toolCallId"]
        {
            return Ok(false);
        }
    } else {
        Store::write_observation(tx, project, &obs.trace_id, obs)?;
    }
    Store::remove_moved_observation(tx, project, old_trace, &obs.id, obs)?;
    Ok(true)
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
