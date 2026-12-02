use super::{Agent, ROWS_PER_TRANSACTION, normalize::antigravity_step_id};
use crate::{
    model::{Observation, Record, Trace, stable_id},
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{Params, Transaction, params};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::{Bound, RangeInclusive},
};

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
        let previous = repair_observation_references(tx, project, &session, agent.label())?;
        repair_experiment_references(tx, project, agent, conversation)?;
        remove_empty_traces(tx, project, previous)?;
    }
    refresh_trace_context(tx, project, &session, agent.label())?;
    reconcile_outputs(
        tx,
        project,
        "t.session=?2 AND t.source=?3",
        params![project, session, agent.label()],
    )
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

fn refresh_trace_context(
    tx: &Transaction,
    project: &str,
    session: &str,
    source: &str,
) -> Result<()> {
    // Steps already sharing a prompt's trace can be refreshed even without numeric indices.
    const PROMPTS: &str = "WITH prompts AS (
        SELECT t.id AS trace,o.start_ns,coalesce(o.data->'$.input','null') AS input
        FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
        WHERE t.project=?1 AND t.session=?2 AND t.source=?3
          AND o.kind='EVENT' AND o.data->>'$.metadata.type'='USER_INPUT'
        GROUP BY t.id HAVING count(*)=1
    )";
    let scope = [project, session, source];
    tx.prepare_cached(&format!(
        "{PROMPTS}
         UPDATE observations AS o SET start_ns=prompt.start_ns,
             data=json_set(o.data,'$.input',json(prompt.input),'$.start_ns',prompt.start_ns,
                           '$.end_ns',max(o.data->>'$.end_ns',prompt.start_ns))
         FROM prompts AS prompt
         WHERE o.project=?1 AND o.trace=prompt.trace
           AND o.kind='GENERATION' AND o.data->>'$.metadata.type'='PLANNER_RESPONSE'
           AND (o.start_ns<>prompt.start_ns OR o.data->'$.input' IS NOT prompt.input)",
    ))?
    .execute(scope)?;
    tx.prepare_cached(&format!(
        "{PROMPTS}, bounds AS (
            SELECT t.id AS trace,min(o.start_ns) AS start_ns,
                   max(max(o.start_ns,coalesce(o.data->>'$.end_ns',o.start_ns))) AS end_ns
            FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
            WHERE t.project=?1 AND t.session=?2 AND t.source=?3 GROUP BY t.id
         )
         UPDATE traces AS t SET start_ns=bounds.start_ns,
             data=json_set(t.data,'$.start_ns',bounds.start_ns,'$.end_ns',bounds.end_ns,
                           '$.input',json(coalesce(prompt.input,t.data->'$.input','null')))
         FROM bounds LEFT JOIN prompts AS prompt ON prompt.trace=bounds.trace
         WHERE t.project=?1 AND t.id=bounds.trace
           AND (t.start_ns<>bounds.start_ns OR t.data->>'$.start_ns' IS NOT bounds.start_ns
                OR t.data->>'$.end_ns' IS NOT bounds.end_ns
                OR (prompt.trace IS NOT NULL AND t.data->'$.input' IS NOT prompt.input))",
    ))?
    .execute(scope)?;
    Ok(())
}

fn reconcile_outputs(
    tx: &Transaction,
    project: &str,
    scope: &str,
    bindings: impl Params,
) -> Result<()> {
    // A compact snapshot can omit any step. Use the observations that survived the merge.
    let mut query = tx.prepare_cached(&format!(
        "SELECT t.id,coalesce(o.data->'$.metadata.stepIndex','null'),
                CASE WHEN o.data->>'$.level'<>'ERROR' THEN o.data->'$.output' END
         FROM traces t LEFT JOIN observations o ON o.project=t.project AND o.trace=t.id
             AND o.kind='GENERATION' AND o.data->>'$.metadata.type'='PLANNER_RESPONSE'
         WHERE t.project=?1 AND {scope} ORDER BY t.id,o.start_ns,o.id",
    ))?;
    let mut rows = query.query(bindings)?;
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
        move_observation(tx, project, observation, &previous, trace)?;
    }
    if !previous_traces.is_empty() {
        reconcile_outputs(
            tx,
            project,
            "t.id IN (SELECT value FROM json_each(?2))",
            params![project, serde_json::to_string(&previous_traces)?],
        )?;
    }
    remove_empty_traces(tx, project, previous_traces)
}

fn move_observation(
    tx: &Transaction,
    project: &str,
    observation: &str,
    previous: &str,
    trace: &str,
) -> Result<()> {
    Store::remove_moved_observation(tx, project, (previous, observation), (trace, observation))?;
    // The previous trace may be pruned after its last attachment moves.
    tx.execute(
        "UPDATE media SET trace=?4 WHERE project=?1 AND trace=?2
         AND EXISTS(SELECT 1 FROM media_trace_links l WHERE l.project=?1 AND l.media_id=media.id
                    AND l.trace=?4 AND l.observation=?3)
         AND NOT EXISTS(SELECT 1 FROM media_trace_links l WHERE l.project=?1 AND l.media_id=media.id AND l.trace=?2)",
        params![project, previous, observation, trace],
    )?;
    Ok(())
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
             UNION
             SELECT trace,data->>'$.observationId' FROM scores
             WHERE project=?1 AND trace IS NOT NULL AND json_type(data,'$.observationId')='text'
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
        move_observation(tx, project, &observation, &previous, &trace)?;
        previous_traces.insert(previous);
    }
    Ok(previous_traces)
}

pub(super) fn repair_experiment_references(
    tx: &Transaction,
    project: &str,
    agent: Agent,
    conversation: &str,
) -> Result<()> {
    let session = format!("{}:{conversation}", agent.id());
    let scope = params![project, session, agent.label()];
    let mut query = tx.prepare_cached(
        "SELECT t.id,t.start_ns,t.data->>'$.end_ns',
                EXISTS(SELECT 1 FROM resources r WHERE r.project=?1 AND r.kind='experiment-items'
                           AND r.data->>'$.traceId'=t.id AND r.data->>'$.observationId' IS NULL),
                (SELECT count(*) FROM observations o WHERE o.project=?1 AND o.trace=t.id)
         FROM traces t WHERE t.project=?1 AND t.session=?2 AND t.source=?3 AND t.data->>'$.input' IS NULL",
    )?;
    let provisional = query
        .query_map(scope, |row| {
            Ok((
                row.get::<_, String>(0)?,
                ProvisionalTrace {
                    bounds: row.get::<_, i64>(1)?..=row.get::<_, i64>(2)?,
                    needs_repair: row.get(3)?,
                    retained: row.get(4)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    if !provisional.values().any(|trace| trace.needs_repair) {
        return Ok(());
    }
    // Backfill can split the old candidates across traces and retime a generation's start
    // to its prompt. Its end still supplies the original comparison time.
    let mut observations = tx.prepare_cached(
        "SELECT o.trace,o.id,o.data->'$.metadata.stepIndex',
                CASE WHEN o.kind='GENERATION' THEN o.data->>'$.end_ns' ELSE o.start_ns END,
                CASE WHEN o.kind='GENERATION' THEN 0 WHEN o.parent IS NULL THEN 1 ELSE 2 END
         FROM traces t JOIN observations o ON o.project=t.project AND o.trace=t.id
         WHERE t.project=?1 AND t.session=?2 AND t.source=?3 AND o.data->>'$.metadata.stepIndex' IS NOT NULL
         AND o.data->>'$.metadata.type'<>'USER_INPUT'",
    )?;
    let mut rows = observations.query(scope)?;
    let mut anchors = BTreeMap::new();
    let mut provisional_starts = BTreeSet::new();
    let mut steps = Vec::new();
    while let Some(row) = rows.next()? {
        let step: Value = decode(&row.get::<_, String>(2)?)?;
        let Some(id) = antigravity_step_id(&step) else {
            continue;
        };
        let candidate = ComparisonStep {
            trace: row.get(0)?,
            observation: row.get(1)?,
            index: id.parse().ok(),
            time: row.get(3)?,
            priority: row.get(4)?,
        };
        let previous = stable_id(&[agent.id(), conversation, &id], 16);
        if let Some(old_trace) = provisional.get(&previous) {
            if let Some(index) = candidate.index
                && old_trace.bounds.contains(&candidate.time)
            {
                provisional_starts.insert(index);
            }
            if old_trace.needs_repair {
                anchors
                    .entry(previous)
                    .and_modify(|existing| *existing = None)
                    .or_insert(Some(steps.len()));
            }
        }
        steps.push(candidate);
    }
    drop(rows);
    let mut previous_traces = BTreeSet::new();
    for (previous, anchor) in anchors {
        let Some(position) = anchor else {
            continue;
        };
        let first = &steps[position];
        let old_trace = &provisional[&previous];
        let next = first.index.and_then(|index| {
            provisional_starts
                .range((Bound::Excluded(index), Bound::Unbounded))
                .next()
                .copied()
        });
        let Some(observation) = legacy_comparison_observation(
            &steps,
            first,
            &previous,
            &old_trace.bounds,
            next,
            old_trace.retained,
        )
        .filter(|step| step.trace != previous) else {
            continue;
        };
        tx.execute(
            "UPDATE resources SET data=json_set(data,'$.traceId',?3,'$.observationId',?4)
             WHERE project=?1 AND kind='experiment-items' AND data->>'$.traceId'=?2 AND data->>'$.observationId' IS NULL",
            params![project, previous, observation.trace, observation.observation],
        )?;
        previous_traces.insert(previous);
    }
    remove_empty_traces(tx, project, previous_traces)
}

struct ProvisionalTrace {
    bounds: RangeInclusive<i64>,
    needs_repair: bool,
    retained: i64,
}

struct ComparisonStep {
    trace: String,
    observation: String,
    index: Option<u64>,
    time: i64,
    priority: u8,
}

fn legacy_comparison_observation<'a>(
    steps: &'a [ComparisonStep],
    anchor: &ComparisonStep,
    previous: &str,
    bounds: &RangeInclusive<i64>,
    next_anchor: Option<u64>,
    mut retained: i64,
) -> Option<&'a ComparisonStep> {
    if !bounds.contains(&anchor.time) {
        return None;
    }
    let mut eligible = Vec::new();
    for step in steps.iter().filter(|step| bounds.contains(&step.time)) {
        match (anchor.index, step.index) {
            (Some(first), Some(index))
                if index < first || next_anchor.is_some_and(|next| index >= next) =>
            {
                continue;
            }
            (Some(_), Some(_)) => {}
            _ if std::ptr::eq(step, anchor) => {}
            _ => return None,
        }
        eligible.push(step);
    }
    eligible.sort_unstable_by(|left, right| {
        (left.time, &left.observation).cmp(&(right.time, &right.observation))
    });
    if eligible.first()?.time != *bounds.start() || eligible.last()?.time != *bounds.end() {
        return None;
    }
    let mut by_step = (0..eligible.len()).collect::<Vec<_>>();
    by_step.sort_unstable_by_key(|&position| eligible[position].index);
    if by_step
        .windows(2)
        .any(|pair| eligible[pair[0]].index == eligible[pair[1]].index)
    {
        return None;
    }

    // The time bounds are extrema, so both can be reached before the last step by index.
    // Every prefix that reaches both bounds and includes the retained steps must agree.
    let mut by_time = BTreeSet::new();
    let mut by_priority = BTreeSet::new();
    let mut reached_start = false;
    let mut reached_end = false;
    let mut winner = None;
    for position in by_step {
        let step = eligible[position];
        by_time.insert(position);
        by_priority.insert((step.priority, position));
        if by_time.len() > 10_000 {
            let last = by_time.pop_last()?;
            by_priority.remove(&(eligible[last].priority, last));
        }
        reached_start |= step.time == *bounds.start();
        reached_end |= step.time == *bounds.end();
        retained -= i64::from(step.trace == previous);
        if reached_start && reached_end && retained == 0 {
            let (_, selected) = *by_priority.first()?;
            if winner.replace(selected).is_some_and(|old| old != selected) {
                return None;
            }
        }
    }
    winner.map(|position| eligible[position])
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_comparison_rejects_ambiguous_ranges_and_honors_the_next_anchor() {
        let step = |index, time, priority, id: &str| ComparisonStep {
            trace: format!("trace-{index}"),
            observation: id.to_owned(),
            index: Some(index),
            time,
            priority,
        };
        let steps = [
            step(11, 20, 1, "tool"),
            step(13, 10, 0, "reply"),
            step(15, 10, 0, "another-reply"),
        ];
        assert!(
            legacy_comparison_observation(&steps, &steps[0], "old", &(10..=20), None, 0).is_none()
        );
        let result =
            legacy_comparison_observation(&steps, &steps[0], "old", &(10..=20), Some(15), 0)
                .unwrap();
        assert_eq!(result.observation, "reply");
        assert_eq!(result.trace, "trace-13");
        assert!(
            legacy_comparison_observation(&steps, &steps[0], "old", &(10..=20), Some(13), 0)
                .is_none()
        );
    }
}
