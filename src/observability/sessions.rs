use super::projections::{
    compact_io, event_wire, graph_nodes, hide_tool_fields, observation, observation_metrics,
    observation_wire, options, trace_filter_options, trace_observation, trace_rows,
};
use crate::shared::fail;
use crate::shared::query::{includes, paginate, table_page};
use crate::{
    model::{Observation, Trace, TraceFilter, iso, parse_time},
    shared::required,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_SESSION_OBSERVATIONS: usize = 10_000;

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let result = match name {
        "sessions.hasAny" | "sessions.hasAnyFromEvents" => {
            json!(store.sessions(project, 0, 0)?.1 > 0)
        }
        "sessions.tracesFromEvents" => {
            let traces = session_traces(store, project, required(input, "sessionId")?)?;
            json!(wire_session_traces(
                store,
                project,
                traces,
                &input["filter"]
            )?)
        }
        "sessions.observationsForSessionFromEvents" => {
            let session = required(input, "sessionId")?;
            session_observations(store, project, session)?
        }
        "sessions.agentGraphDataForSessionFromEvents" => {
            let session = required(input, "sessionId")?;
            let from = parse_time(&input["minStartTime"]).context("Invalid graph start time")?;
            let to = parse_time(&input["maxStartTime"]).context("Invalid graph end time")?;
            let rows = session_event_rows(store, project, session)?;
            json!(graph_nodes(
                &rows[..rows.len().min(MAX_SESSION_OBSERVATIONS)],
                Some(from),
                Some(to)
            ))
        }
        "sessions.byIdWithScores" | "sessions.byIdWithScoresFromEvents" => {
            let session = required(input, "sessionId")?;
            let traces = session_traces(store, project, session)?;
            if traces.is_empty() {
                return Err(fail("NOT_FOUND", "Session not found"));
            }
            let mut details = session_metrics(store, project, session, &traces)?;
            details["users"] = json!(
                traces
                    .iter()
                    .filter_map(|trace| trace.user_id.as_deref())
                    .collect::<std::collections::BTreeSet<_>>()
            );
            details["countTraces"] = json!(traces.len());
            details["projectId"] = json!(project);
            details["environment"] = json!(traces[0].environment);
            details["bookmarked"] = session_bookmarked(store, project, session)?;
            details["public"] = json!(false);
            let scores: Vec<_> = store
                .scores(project, None, None, i64::MAX as usize, 0)?
                .0
                .into_iter()
                .filter(|score| score["sessionId"] == session)
                .collect();
            details["scores"] = json!(scores);
            if name == "sessions.byIdWithScores" {
                details["traces"] =
                    json!(wire_session_traces(store, project, traces, &Value::Null)?);
            }
            details
        }
        "sessions.metrics" | "sessions.metricsFromEvents" => {
            let ids = input["sessionIds"]
                .as_array()
                .context("Session IDs are required")?;
            if ids.len() > 500 {
                bail!("Too many session IDs");
            }
            let mut results = Vec::new();
            for id in ids {
                let session = id.as_str().context("Invalid session ID")?;
                let traces = session_traces(store, project, session)?;
                if !traces.is_empty() {
                    results.push(session_metrics(store, project, session, &traces)?);
                }
            }
            json!(results)
        }
        "sessions.filterOptions" | "sessions.filterOptionsFromEvents" => {
            let rows: Vec<_> = trace_rows(store, project, input)?
                .into_iter()
                .filter(|row| !row["sessionId"].is_null())
                .collect();
            let choices = trace_filter_options(store, project, &rows)?;
            json!({"userIds":choices["users"],"tags":choices["tags"],"environment":options(&rows,"environment"),
                "scores_avg":choices["scores_avg"],"score_categories":choices["score_categories"],"score_booleans":choices["score_booleans"]})
        }
        "sessions.previewTree" => {
            let traces = session_traces(store, project, required(input, "sessionId")?)?;
            let mut previews = Vec::new();
            for trace in traces.iter().take(100) {
                let (rows, count) = store.observations(project, Some(&trace.id), None, 100, 0)?;
                previews.push(json!({"id":trace.id,"name":trace.name,"timestamp":iso(trace.start_ns),
                    "truncated":count>rows.len(),"observations":rows.iter().map(|row|observation_wire(row,project,false)).collect::<Vec<_>>() }));
            }
            json!(previews)
        }
        "sessions.observationsForTraceFromEvents" | "sessions.observationFullIOFromEvents" => {
            let trace_id = required(input, "traceId")?;
            let session_id = required(input, "sessionId")?;
            let trace = store
                .trace(project, trace_id)?
                .filter(|trace| trace.session_id.as_deref() == Some(session_id))
                .ok_or_else(|| fail("NOT_FOUND", "Trace does not belong to this session"))?;
            if name == "sessions.observationFullIOFromEvents" {
                let row = observation(store, project, trace_id, required(input, "observationId")?)?
                    .ok_or_else(|| fail("NOT_FOUND", "Observation not found"))?;
                let mut wire =
                    json!({"input":row.input,"output":row.output,"metadata":row.metadata});
                compact_io(&mut wire, None);
                wire
            } else {
                let mut options = input.clone();
                options["filter"] = json!(
                    input["filter"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|filter| filter["type"] != "positionInTrace")
                        .collect::<Vec<_>>()
                );
                let observed = store
                    .observations(project, Some(&trace.id), None, 10_000, 0)?
                    .0;
                let mut rows = Vec::new();
                for item in &observed {
                    let wire = item.public(project);
                    if !includes(&wire, &options["filter"]) {
                        continue;
                    }
                    let mut wire = observation_wire(item, project, true);
                    for field in ["input", "output", "metadata"] {
                        let length = wire[field].as_str().map(str::len).unwrap_or(0);
                        let truncated = length > 10_000;
                        wire[format!("{field}Length")] = json!(length);
                        wire[format!("{field}Truncated")] = json!(truncated);
                        if truncated {
                            wire[field] = json!(
                                wire[field]
                                    .as_str()
                                    .unwrap()
                                    .chars()
                                    .take(4_000)
                                    .collect::<String>()
                            );
                        }
                    }
                    if wire["metadataTruncated"] == true {
                        hide_tool_fields(&mut wire);
                    }
                    rows.push(wire);
                }
                let position = input["filter"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|filter| filter["type"] == "positionInTrace");
                if let Some(position) = position {
                    let index =
                        position["value"].as_u64().unwrap_or(1).clamp(1, 10_000) as usize - 1;
                    let item = match position["key"].as_str() {
                        Some("last" | "nthFromEnd") => rows.iter().rev().nth(index),
                        Some("root") => rows.iter().find(|row| row["isRootObservation"] == true),
                        _ => rows.get(index),
                    };
                    json!(item.into_iter().collect::<Vec<_>>())
                } else {
                    json!(rows.into_iter().take(51).collect::<Vec<_>>())
                }
            }
        }
        "sessions.bookmark" => {
            let id = required(input, "sessionId")?;
            if session_traces(store, project, id)?.is_empty() {
                return Err(fail("NOT_FOUND", "Session not found"));
            }
            let saved = input["bookmarked"]
                .as_bool()
                .context("Bookmark value is required")?;
            store.access(|conn| {
                let key = session_key(project, id);
                if saved {
                    conn.execute(
                        "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,true)",
                        [key],
                    )?;
                } else {
                    conn.execute("DELETE FROM settings WHERE key=?1", [key])?;
                }
                Ok(())
            })?;
            Value::Null
        }
        "sessions.all"
        | "sessions.allFromEvents"
        | "sessions.countAll"
        | "sessions.countAllFromEvents" => {
            let rows = session_rows(store, project, input)?;
            if name.contains("countAll") {
                json!({ "totalCount": rows.len() })
            } else {
                json!({ "sessions": paginate(rows, &table_page(input))? })
            }
        }
        _ => {
            return Err(fail(
                "NOT_IMPLEMENTED",
                format!("Workspace procedure is unavailable: {name}"),
            ));
        }
    };
    Ok(result)
}

pub(crate) fn session_rows(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
    let (traces, _) = store.traces(project, &TraceFilter::default(), i64::MAX as usize, 0)?;
    let (sessions, _) = store.sessions(project, i64::MAX as usize, 0)?;
    let by_id = traces
        .iter()
        .filter_map(|trace| trace.session_id.as_deref().map(|id| (id, trace)))
        .fold(BTreeMap::<_, Vec<_>>::new(), |mut groups, (id, trace)| {
            groups.entry(id).or_default().push(trace);
            groups
        });
    let mut rows = sessions
        .into_iter()
        .filter_map(|mut row| {
            let group = by_id.get(row["id"].as_str()?)?;
            row["environment"] = json!(group[0].environment);
            row["countTraces"] = row["traceCount"].clone();
            row["userIds"] = json!(
                group
                    .iter()
                    .filter_map(|trace| trace.user_id.as_deref())
                    .collect::<std::collections::BTreeSet<_>>()
            );
            row["traceTags"] = json!(
                group
                    .iter()
                    .flat_map(|trace| trace.tags.iter())
                    .collect::<std::collections::BTreeSet<_>>()
            );
            Some(row)
        })
        .collect::<Vec<_>>();
    let prefix = session_key(project, "");
    let bookmarks = store.access(|conn| {
        let mut statement = conn.prepare(
            "SELECT substr(key,length(?1)+1) FROM settings WHERE substr(key,1,length(?1))=?1",
        )?;
        Ok(statement
            .query_map([prefix], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?)
    })?;
    for row in &mut rows {
        row["bookmarked"] = json!(bookmarks.contains(required(row, "id")?));
    }
    rows.retain(|row| includes(row, &input["filter"]));
    Ok(rows)
}

fn session_traces(store: &Store, project: &str, id: &str) -> Result<Vec<Trace>> {
    Ok(store
        .traces(
            project,
            &TraceFilter {
                session: Some(id),
                ..Default::default()
            },
            i64::MAX as usize,
            0,
        )?
        .0)
}

fn session_event_rows(store: &Store, project: &str, session: &str) -> Result<Vec<Observation>> {
    let rows = store.access(|conn| {
        let mut statement = conn.prepare(
            "SELECT true AS observed,o.data,o.start_ns,o.trace,o.id FROM traces t
             JOIN observations o ON o.project=t.project AND o.trace=t.id
             WHERE t.project=?1 AND t.session=?2
             UNION ALL
             SELECT false,t.data,t.start_ns,t.id,t.id FROM traces t
             WHERE t.project=?1 AND t.session=?2 AND NOT EXISTS
                 (SELECT 1 FROM observations o WHERE o.project=t.project AND o.trace=t.id)
             ORDER BY 3,4,5 LIMIT ?3",
        )?;
        statement
            .query_map(
                params![
                    project,
                    session,
                    i64::try_from(MAX_SESSION_OBSERVATIONS + 1)?
                ],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?)),
            )?
            .map(|row| {
                let (observed, data) = row?;
                if observed {
                    decode(&data)
                } else {
                    Ok(trace_observation(&decode(&data)?))
                }
            })
            .collect::<Result<Vec<_>>>()
    })?;
    if rows.is_empty() {
        return Err(fail("NOT_FOUND", "Session not found"));
    }
    Ok(rows)
}

fn session_observations(store: &Store, project: &str, session: &str) -> Result<Value> {
    let mut rows = session_event_rows(store, project, session)?;
    let cutoff = rows.len() > MAX_SESSION_OBSERVATIONS;
    rows.truncate(MAX_SESSION_OBSERVATIONS);
    let active_ids: BTreeSet<_> = rows.iter().map(|row| row.trace_id.as_str()).collect();
    let traces = store.access(|conn| {
        let mut statement =
            conn.prepare("SELECT id,data FROM traces WHERE project=?1 AND session=?2")?;
        let mut rows = statement.query(params![project, session])?;
        let mut traces = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            if active_ids.contains(id) {
                traces.insert(id.to_owned(), decode::<Trace>(row.get_ref(1)?.as_str()?)?);
            }
        }
        Ok(traces)
    })?;
    let observations = rows
        .iter()
        .filter_map(|row| {
            let trace = traces.get(&row.trace_id)?;
            Some(event_wire(row, trace, project, false))
        })
        .collect::<Vec<_>>();
    let scores = store.access(|conn| {
        let mut statement = conn.prepare(
            "SELECT s.trace,s.data FROM traces t JOIN scores s ON s.project=t.project AND s.trace=t.id
             WHERE t.project=?1 AND t.session=?2 ORDER BY s.created_ns DESC,s.id",
        )?;
        let mut result = Vec::new();
        for row in statement.query_map(params![project, session], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (trace, raw) = row?;
            if active_ids.contains(trace.as_str()) {
                let mut score: Value = decode(&raw)?;
                score["projectId"] = json!(project);
                result.push(score);
            }
        }
        Ok(result)
    })?;
    let (corrections, scores): (Vec<_>, Vec<_>) = scores
        .into_iter()
        .partition(|row| row["dataType"] == "CORRECTION");
    Ok(
        json!({"observations":observations,"scores":scores,"corrections":corrections,
        "cutoffObservationsAfterMaxCount":cutoff,"maxObservationsPerSession":MAX_SESSION_OBSERVATIONS}),
    )
}

fn session_key(project: &str, id: &str) -> String {
    format!("session-bookmark:{project}:{id}")
}

fn session_bookmarked(store: &Store, project: &str, id: &str) -> Result<Value> {
    store.access(|conn| {
        Ok(json!(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
            [session_key(project, id)],
            |row| row.get::<_, bool>(0)
        )?))
    })
}

fn wire_session_traces(
    store: &Store,
    project: &str,
    traces: Vec<Trace>,
    filters: &Value,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for trace in traces {
        let mut wire = trace.public();
        if !includes(&wire, filters) {
            continue;
        }
        wire["projectId"] = json!(project);
        wire["scores"] = json!(store.scores(project, Some(&trace.id), None, 500, 0)?.0);
        compact_io(&mut wire, None);
        rows.push(wire);
    }
    rows.reverse();
    Ok(rows)
}

fn session_metrics(store: &Store, project: &str, id: &str, traces: &[Trace]) -> Result<Value> {
    let mut all = Vec::new();
    for trace in traces {
        all.extend(
            store
                .observations(project, Some(&trace.id), None, i64::MAX as usize, 0)?
                .0,
        );
    }
    let times = traces.iter().map(|trace| trace.start_ns).min().zip(
        traces
            .iter()
            .map(|trace| trace.end_ns.max(trace.start_ns))
            .max(),
    );
    let duration = times.map(|(start, end)| crate::model::seconds(start, end));
    let mut data = observation_metrics(&all);
    // Langfuse matches input and output cost keys by case-insensitive substring.
    for (field, kind) in [("inputCost", "input"), ("outputCost", "output")] {
        let cost = all
            .iter()
            .filter_map(|obs| obs.cost.as_object())
            .flatten()
            .filter(|(key, _)| key.to_ascii_lowercase().contains(kind))
            .filter_map(|(_, value)| value.as_f64())
            .sum::<f64>();
        data[field] = json!(cost);
    }
    data["id"] = json!(id);
    data["sessionId"] = json!(id);
    data["trace_count"] = json!(traces.len());
    data["total_observations"] = json!(all.len());
    data["sessionDuration"] = json!(duration);
    data["promptTokens"] = data["inputUsage"].clone();
    data["completionTokens"] = data["outputUsage"].clone();
    data["totalTokens"] = data["totalUsage"].clone();
    data["minTimestamp"] = json!(times.map(|(start, _)| iso(start)));
    data["maxTimestamp"] = json!(times.map(|(_, end)| iso(end)));
    Ok(data)
}

pub(crate) fn serialize_session_costs(data: &mut Value) -> Vec<String> {
    let mut paths = Vec::new();
    for (index, row) in data.as_array_mut().into_iter().flatten().enumerate() {
        for key in ["inputCost", "outputCost", "totalCost"] {
            if let Some(value) = row.get_mut(key)
                && let Some(number) = value.as_number()
            {
                let text = if number.as_f64() == Some(0.0) {
                    "0".to_owned()
                } else {
                    number.to_string()
                };
                *value = Value::String(text);
                paths.push(format!("{index}.{key}"));
            }
        }
    }
    paths
}
