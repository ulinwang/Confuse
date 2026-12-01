use super::{Agent, ROWS_PER_TRANSACTION, normalize::antigravity_step_id};
use crate::{
    model::{Observation, Record, Trace, stable_id},
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{Transaction, params};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn reconcile_snapshot(
    tx: &Transaction,
    project: &str,
    agent: Agent,
    conversation: &str,
    repair_links: bool,
) -> Result<()> {
    let session = format!("{}:{conversation}", agent.id());
    reattach_stored_steps(tx, project, &session, agent.label())?;
    if repair_links {
        let mut previous = repair_observation_references(tx, project, &session, agent.label())?;
        repair_experiment_references(tx, project, agent, conversation, &session, &mut previous)?;
        remove_empty_traces(tx, project, previous)?;
    }
    reconcile_outputs(tx, project, &session, agent.label())
}

fn reattach_stored_steps(
    tx: &Transaction,
    project: &str,
    session: &str,
    source: &str,
) -> Result<()> {
    let mut query = tx.prepare_cached(
        "SELECT o.id,o.trace,o.data->'$.metadata.stepIndex',o.data->>'$.metadata.type',t.received_ns
         FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
         WHERE t.project=?1 AND t.session=?2 AND t.source=?3
         AND o.data->>'$.metadata.stepIndex' IS NOT NULL AND o.data->>'$.metadata.type' IS NOT NULL
         ORDER BY t.received_ns DESC,o.trace,o.id",
    )?;
    let mut rows = query.query(params![project, session, source])?;
    let mut prompts = BTreeMap::new();
    let mut steps = Vec::new();
    while let Some(row) = rows.next()? {
        let raw: Value = decode(&row.get::<_, String>(2)?)?;
        let Some(index) = antigravity_step_id(&raw).and_then(|id| id.parse::<u64>().ok()) else {
            continue;
        };
        let id: String = row.get(0)?;
        let trace: String = row.get(1)?;
        if row.get::<_, String>(3)? == "USER_INPUT" {
            prompts
                .entry(index)
                .and_modify(|prompt| *prompt = None)
                .or_insert(Some((trace, id)));
        } else {
            steps.push((index, trace, id, row.get::<_, i64>(4)?));
        }
    }
    drop(rows);
    let mut read_move = tx.prepare_cached(
        "SELECT t.data,prompt.start_ns,coalesce(prompt.data->'$.input','null'),o.data
         FROM traces t JOIN observations prompt ON prompt.project=t.project AND prompt.trace=t.id AND prompt.id=?3
         JOIN observations o ON o.project=t.project AND o.id=?4 AND o.trace IN (?5,t.id)
         WHERE t.project=?1 AND t.id=?2
         ORDER BY (o.trace=t.id) DESC LIMIT 1",
    )?;
    let mut moved = BTreeSet::new();
    let mut records = Vec::new();
    for (index, previous, id, received) in &steps {
        let Some((_, Some((target, prompt)))) = prompts.range(..*index).next_back() else {
            continue;
        };
        if previous == target || !moved.insert(id) {
            continue;
        }
        // A fresh copy in the destination takes precedence over an older duplicate.
        let (trace, start, input, observation) =
            read_move.query_row(params![project, target, prompt, id, previous], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;
        let mut trace: Trace = decode(&trace)?;
        let mut observation: Observation = decode(&observation)?;
        observation.trace_id = target.clone();
        if observation.metadata["type"] == "PLANNER_RESPONSE" {
            observation.input = decode(&input)?;
            observation.start_ns = start;
        }
        observation.end_ns = observation.end_ns.max(start);
        trace.end_ns = trace.end_ns.max(observation.end_ns);
        trace.received_ns = trace.received_ns.max(*received);
        trace.output = Value::Null;
        records.push(Record {
            trace,
            observation: Some(observation),
            root: false,
        });
        if records.len() == ROWS_PER_TRANSACTION {
            write_records(tx, project, &records)?;
            records.clear();
        }
    }
    if !records.is_empty() {
        write_records(tx, project, &records)?;
    }
    Ok(())
}

fn reconcile_outputs(tx: &Transaction, project: &str, session: &str, source: &str) -> Result<()> {
    // A compact snapshot can omit any step. Use the observations that survived the merge.
    let mut query = tx.prepare_cached(
        "SELECT o.trace,coalesce(o.data->'$.metadata.stepIndex','null'),
                CASE WHEN o.data->>'$.level'<>'ERROR' THEN o.data->'$.output' END
         FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
         WHERE t.project=?1 AND t.session=?2 AND t.source=?3
         AND o.kind='GENERATION' AND o.data->>'$.metadata.type'='PLANNER_RESPONSE'
         ORDER BY o.trace,o.start_ns,o.id",
    )?;
    let mut rows = query.query(params![project, session, source])?;
    let mut replies = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let trace = row.get::<_, String>(0)?;
        let latest = replies
            .entry(trace)
            .or_insert_with(|| (None, "null".to_owned()));
        let Some(output) = row.get::<_, Option<String>>(2)? else {
            continue;
        };
        let value: Value = decode(&output)?;
        if value.is_null() || value.as_str().is_some_and(|text| text.trim().is_empty()) {
            continue;
        }
        let index: Value = decode(&row.get::<_, String>(1)?)?;
        let step = antigravity_step_id(&index).and_then(|id| id.parse::<u64>().ok());
        if step >= latest.0 {
            *latest = (step, output);
        }
    }
    drop(rows);
    let mut update = tx.prepare_cached(
        "UPDATE traces SET data=json_set(data,'$.output',json(?3))
         WHERE project=?1 AND id=?2 AND data->'$.output' IS NOT ?3",
    )?;
    for (trace, (_, output)) in replies {
        update.execute(params![project, trace, output])?;
    }
    Ok(())
}

pub(super) fn write_records(tx: &Transaction, project: &str, records: &[Record]) -> Result<()> {
    let mut previous_traces = BTreeSet::new();
    let mut moves = Vec::new();
    let mut find_previous = tx.prepare_cached(
        "SELECT trace FROM observations WHERE project=?1 AND id=?2 AND trace<>?3
         AND EXISTS(SELECT 1 FROM traces WHERE project=?1 AND id=observations.trace AND session=?4 AND source=?5)",
    )?;
    for record in records {
        let Some(observation) = &record.observation else {
            continue;
        };
        let previous = find_previous.query_map(
            params![
                project,
                observation.id,
                record.trace.id,
                record.trace.session_id,
                record.trace.source
            ],
            |row| row.get::<_, String>(0),
        )?;
        for trace in previous {
            let trace = trace?;
            previous_traces.insert(trace.clone());
            moves.push((trace, observation.id.as_str(), record.trace.id.as_str()));
        }
    }
    for trace in &previous_traces {
        pin_experiment_observations(tx, project, trace)?;
    }
    Store::write_records(tx, project, records)?;
    for (previous, observation, trace) in moves {
        Store::move_observation_references(tx, project, observation, &previous, trace)?;
        tx.execute(
            "DELETE FROM observations WHERE project=?1 AND trace=?2 AND id=?3",
            params![project, previous, observation],
        )?;
    }
    remove_empty_traces(tx, project, previous_traces)
}

fn pin_experiment_observations(tx: &Transaction, project: &str, trace: &str) -> Result<()> {
    // Pin the same observation the comparison used before backfill, including across batches.
    tx.execute(
        "UPDATE resources SET data=json_set(data,'$.observationId',(
             SELECT id FROM (SELECT id,kind,parent,start_ns FROM observations
                           WHERE project=?1 AND trace=?2 ORDER BY start_ns,id LIMIT 10000)
             ORDER BY CASE WHEN kind='GENERATION' THEN 0 WHEN parent IS NULL THEN 1 ELSE 2 END,start_ns,id LIMIT 1))
         WHERE project=?1 AND kind='experiment-items' AND data->>'$.traceId'=?2 AND data->>'$.observationId' IS NULL",
        params![project, trace],
    )?;
    Ok(())
}

fn repair_observation_references(
    tx: &Transaction,
    project: &str,
    session: &str,
    source: &str,
) -> Result<BTreeSet<String>> {
    // A pruned source trace can be repaired when its observation has one destination in the project.
    let mut query = tx.prepare_cached(
        "WITH stale(trace,observation) AS (
             SELECT data->>'$.sourceTraceId',data->>'$.sourceObservationId' FROM resources
             WHERE project=?1 AND kind='dataset-items'
             UNION
             SELECT data->>'$.sourceTraceId',data->>'$.sourceObservationId' FROM dataset_item_history
             WHERE project=?1 AND deleted=0
             UNION
             SELECT data->>'$.traceId',data->>'$.observationId' FROM resources
             WHERE project=?1 AND kind='experiment-items'
             UNION
             SELECT trace,observation FROM media_trace_links WHERE project=?1 AND observation<>''
         )
         SELECT stale.trace,stale.observation,min(o.trace) FROM stale
         JOIN observations o ON o.project=?1 AND o.id=stale.observation AND o.trace<>stale.trace
         JOIN traces target ON target.project=?1 AND target.id=o.trace AND target.session=?2 AND target.source=?3
         LEFT JOIN traces previous ON previous.project=?1 AND previous.id=stale.trace
         WHERE NOT EXISTS(SELECT 1 FROM observations prior WHERE prior.project=?1 AND prior.trace=stale.trace AND prior.id=stale.observation)
         AND ((previous.session=?2 AND previous.source=?3) OR (previous.id IS NULL
             AND NOT EXISTS(SELECT 1 FROM observations duplicate WHERE duplicate.project=?1
                            AND duplicate.id=stale.observation AND duplicate.trace<>o.trace)))
         GROUP BY stale.trace,stale.observation HAVING count(*)=1",
    )?;
    let moves = query
        .query_map(params![project, session, source], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut previous_traces = BTreeSet::new();
    for (previous, observation, trace) in moves {
        Store::move_observation_references(tx, project, &observation, &previous, &trace)?;
        previous_traces.insert(previous);
    }
    Ok(previous_traces)
}

fn repair_experiment_references(
    tx: &Transaction,
    project: &str,
    agent: Agent,
    conversation: &str,
    session: &str,
    previous_traces: &mut BTreeSet<String>,
) -> Result<()> {
    let scope = params![project, session, agent.label()];
    let mut query = tx.prepare_cached(
        "SELECT t.id FROM traces t WHERE t.project=?1 AND t.session=?2 AND t.source=?3
         AND NOT EXISTS(SELECT 1 FROM observations o WHERE o.project=?1 AND o.trace=t.id)
         AND EXISTS(SELECT 1 FROM resources r WHERE r.project=?1 AND r.kind='experiment-items'
                    AND r.data->>'$.traceId'=t.id AND r.data->>'$.observationId' IS NULL)",
    )?;
    let empty = query
        .query_map(scope, |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    if empty.is_empty() {
        return Ok(());
    }
    // A temporary trace ID was derived from the first step it contained.
    let mut observations = tx.prepare_cached(
        "SELECT o.trace,o.id,o.data->'$.metadata.stepIndex'
         FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
         WHERE t.project=?1 AND t.session=?2 AND t.source=?3 AND o.data->>'$.metadata.stepIndex' IS NOT NULL",
    )?;
    let mut rows = observations.query(scope)?;
    let mut destinations = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let step: Value = decode(&row.get::<_, String>(2)?)?;
        let Some(id) = antigravity_step_id(&step) else {
            continue;
        };
        let previous = stable_id(&[agent.id(), conversation, &id], 16);
        if empty.contains(&previous) {
            let target = Some((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
            destinations
                .entry(previous)
                .and_modify(|existing| *existing = None)
                .or_insert(target);
        }
    }
    drop(rows);
    for (previous, target) in destinations {
        if let Some((trace, observation)) = target {
            tx.execute(
                "UPDATE resources SET data=json_set(data,'$.traceId',?3,'$.observationId',?4)
                 WHERE project=?1 AND kind='experiment-items' AND data->>'$.traceId'=?2 AND data->>'$.observationId' IS NULL",
                params![project, previous, trace, observation],
            )?;
            previous_traces.insert(previous);
        }
    }
    Ok(())
}

fn remove_empty_traces(
    tx: &Transaction,
    project: &str,
    previous_traces: BTreeSet<String>,
) -> Result<()> {
    for trace in previous_traces {
        // Retain trace-level links when only individual observations can be reassigned.
        tx.execute(
            "DELETE FROM traces WHERE project=?1 AND id=?2
             AND NOT EXISTS(SELECT 1 FROM observations WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM scores WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM media WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM media_trace_links WHERE project=?1 AND trace=?2)
             AND NOT EXISTS(SELECT 1 FROM dataset_item_history WHERE project=?1 AND deleted=0
                 AND json_extract(data,'$.sourceTraceId')=?2)
             AND NOT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND (
                 json_extract(data,'$.traceId')=?2 OR json_extract(data,'$.sourceTraceId')=?2
                 OR (json_extract(data,'$.objectType')='TRACE' AND json_extract(data,'$.objectId')=?2)))",
            params![project, trace],
        )?;
    }
    Ok(())
}
