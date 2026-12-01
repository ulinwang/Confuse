use super::fail;
use crate::{
    desktop::required,
    model::{Observation, Trace, TraceFilter, cost_total, iso, now_ns, parse_time, usage_total},
    resources::matches_filters,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

const MAX_SESSION_OBSERVATIONS: usize = 10_000;

pub(super) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let result = match name {
        "traces.hasTracingConfigured" => {
            json!(store.traces(project, &TraceFilter::default(), 0, 0)?.1 > 0)
        }
        "traces.all" | "traces.countAll" | "traces.filterOptions" => {
            let rows = trace_rows(store, project, input)?;
            match name {
                "traces.countAll" => json!({ "totalCount": rows.len() }),
                "traces.filterOptions" => trace_filter_options(store, project, &rows)?,
                _ => json!({ "traces": paginate(rows, &table_page(input))? }),
            }
        }
        "traces.metrics" => {
            let ids = input["traceIds"]
                .as_array()
                .context("Trace IDs are required")?;
            if ids.len() > 500 {
                bail!("Too many trace IDs");
            }
            let mut result = Vec::with_capacity(ids.len());
            for id in ids {
                let id = id.as_str().context("Invalid trace ID")?;
                if let Some(trace) = store.trace(project, id)? {
                    let observations = store
                        .observations(project, Some(id), None, i64::MAX as usize, 0)?
                        .0;
                    let scores = store
                        .scores(project, Some(id), None, i64::MAX as usize, 0)?
                        .0;
                    let mut metrics = observation_metrics(&observations);
                    metrics["id"] = json!(id);
                    metrics["latency"] = json!(crate::model::seconds(trace.start_ns, trace.end_ns));
                    metrics["scores"] = aggregate_scores(scores);
                    result.push(metrics);
                }
            }
            json!(result)
        }
        "traces.byId" | "traces.byIdWithObservationsAndScores" => {
            let id = required(input, "traceId")?;
            let trace = store
                .trace(project, id)?
                .ok_or_else(|| fail("NOT_FOUND", "Trace not found"))?;
            let mut wire = trace.public();
            wire["projectId"] = json!(project);
            wire["createdAt"] = json!(iso(trace.start_ns));
            compact_io(&mut wire, input["verbosity"].as_str());
            if name == "traces.byIdWithObservationsAndScores" {
                let observations = store.observations(project, Some(id), None, 10_000, 0)?.0;
                wire["observations"] = json!(
                    observations
                        .iter()
                        .map(|item| observation_wire(item, project, false))
                        .collect::<Vec<_>>()
                );
                let (corrections, scores): (Vec<_>, Vec<_>) = trace_scores(store, project, id)?
                    .into_iter()
                    .partition(|row| row["dataType"] == "CORRECTION");
                wire["scores"] = json!(scores);
                wire["corrections"] = json!(corrections);
            }
            wire
        }
        "traces.deleteMany" => {
            let ids = input["traceIds"]
                .as_array()
                .context("Trace IDs are required")?;
            if ids.is_empty() || ids.len() > 500 {
                bail!("Select 1 to 500 traces");
            }
            let ids = ids
                .iter()
                .map(|id| id.as_str().context("Invalid trace ID"))
                .collect::<Result<Vec<_>>>()?;
            store.transaction(|tx| {
                for id in ids {
                    tx.execute(
                        "DELETE FROM traces WHERE project=?1 AND id=?2",
                        params![project, id],
                    )?;
                }
                Ok(())
            })?;
            Value::Null
        }
        "events.all" | "events.sessionAll" | "events.countAll" | "events.filterOptions" => {
            let rows = event_rows(store, project, input)?;
            match name {
                "events.countAll" => json!({ "totalCount": rows.len() }),
                "events.filterOptions" => event_filter_options(&rows),
                _ => {
                    let page = table_page(input);
                    let (limit, offset) = pagination(&page)?;
                    let more = rows.len() > offset.saturating_add(limit);
                    json!({ "observations": paginate(rows, &page)?, "hasMore": more })
                }
            }
        }
        "events.listCursor" => {
            let mut rows = event_rows(store, project, input)?;
            let key = |row: &Value| {
                (
                    parse_time(&row["startTime"]).unwrap_or_default(),
                    row["traceId"].as_str().unwrap_or_default().to_owned(),
                    row["id"].as_str().unwrap_or_default().to_owned(),
                )
            };
            rows.sort_by_key(|row| std::cmp::Reverse(key(row)));
            if let Some(cursor) = input["cursor"].as_object() {
                let cursor = (
                    parse_time(&cursor["lastStartTimeTo"]).context("Invalid observation cursor")?,
                    required(&input["cursor"], "lastTraceId")?.to_owned(),
                    required(&input["cursor"], "lastId")?.to_owned(),
                );
                rows.retain(|row| key(row) < cursor);
            }
            let (limit, _) = pagination(input)?;
            let more = rows.len() > limit;
            rows.truncate(limit);
            let next = rows.last().filter(|_| more).map(|row| json!({
                "lastStartTimeTo": row["startTime"], "lastTraceId": row["traceId"], "lastId": row["id"],
            }));
            json!({"observations":rows,"hasMore":more,"nextCursor":next})
        }
        "events.byTraceId" => {
            let id = required(input, "traceId")?;
            let trace = store
                .trace(project, id)?
                .ok_or_else(|| fail("NOT_FOUND", "Trace not found"))?;
            const LIMIT: usize = 10_000;
            let (rows, total) = store.observations(project, Some(id), None, LIMIT, 0)?;
            let mut observations = rows
                .iter()
                .map(|row| event_wire(row, &trace, project, false))
                .collect::<Vec<_>>();
            if observations.is_empty() {
                observations.push(event_wire(
                    &trace_observation(&trace),
                    &trace,
                    project,
                    false,
                ));
            }
            json!({
                "observations": observations,
                "cutoffObservationsAfterMaxCount": total > LIMIT, "maxObservationsPerTrace": LIMIT,
            })
        }
        "events.transcriptByTraceId" => transcript_rows(store, project, input)?,
        "events.topicsTranscriptByTraceId" => {
            let id = required(input, "traceId")?;
            let trace = store
                .trace(project, id)?
                .ok_or_else(|| fail("NOT_FOUND", "Trace not found"))?;
            let text = crate::topics::trace_content(store, project, &trace)?;
            json!({"hasContent":text.is_some(),"text":text,"tooLarge":false})
        }
        "events.getAgentGraphData" | "traces.getAgentGraphData" => {
            let id = required(input, "traceId")?;
            if store.trace(project, id)?.is_none() {
                return Err(fail("NOT_FOUND", "Trace not found"));
            }
            let from = parse_time(&input["minStartTime"]);
            let to = parse_time(&input["maxStartTime"]);
            let (rows, _) = store.observations(project, Some(id), None, 10_000, 0)?;
            json!(graph_nodes(&rows, from, to))
        }
        "events.scoresForTrace" => {
            json!(trace_scores(store, project, required(input, "traceId")?)?)
        }
        "events.batchIO" | "events.experimentBatchIO" => {
            let ids = input["observations"]
                .as_array()
                .context("Observations are required")?;
            if ids.len() > 500 {
                bail!("Too many observations");
            }
            let requested_trace = input["traceId"].as_str();
            let mut result = Vec::with_capacity(ids.len());
            for id in ids {
                let trace = required(id, "traceId")?;
                if requested_trace.is_some_and(|expected| expected != trace) {
                    bail!("Observation trace does not match");
                }
                let observation_id = required(id, "id")?;
                let item = if observation_id == format!("t-{trace}") {
                    store.trace(project, trace)?.as_ref().map(trace_observation)
                } else {
                    observation(store, project, trace, observation_id)?
                };
                if let Some(observation) = item {
                    let mut value = json!({"id": observation.id, "input": observation.input, "output": observation.output, "metadata": observation.metadata});
                    if input["includeToolCalls"] == true {
                        value["toolCalls"] = observation.metadata["toolCalls"].clone();
                    }
                    if name == "events.experimentBatchIO" {
                        let context =
                            super::evaluation_rules::experiment_context(store, project, trace)?;
                        value["experimentItemExpectedOutput"] = context["expectedOutput"].clone();
                        value["experimentItemMetadata"] = context["metadata"].clone();
                    }
                    compact_io(
                        &mut value,
                        input["truncated"]
                            .as_bool()
                            .unwrap_or(true)
                            .then_some("truncated"),
                    );
                    result.push(value);
                }
            }
            json!(result)
        }
        "observations.byId" => {
            let id = required(input, "observationId")?;
            let trace = required(input, "traceId")?;
            let item = if id == format!("t-{trace}") {
                store.trace(project, trace)?.as_ref().map(trace_observation)
            } else {
                store.find_observation(project, Some(trace), id)?
            };
            let row = item.ok_or_else(|| fail("NOT_FOUND", "Observation not found"))?;
            let mut data = observation_wire(&row, project, true);
            compact_io(&mut data, input["verbosity"].as_str());
            data
        }
        "sessions.hasAny" | "sessions.hasAnyFromEvents" => {
            json!(store.sessions(project, 0, 0)?.1 > 0)
        }
        "events.getSdkVersionInfo" => {
            let recent = now_ns() - 7 * 86_400_000_000_000;
            store.access(|conn| {
                Ok(json!({"isOtel":conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM traces WHERE project=?1 AND source='SDK' AND start_ns>=?2)",
                    params![project,recent], |row|row.get::<_,bool>(0),
                )?}))
            })?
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

fn trace_scores(store: &Store, project: &str, trace: &str) -> Result<Vec<Value>> {
    let (mut rows, _) = store.scores(project, Some(trace), None, i64::MAX as usize, 0)?;
    for row in &mut rows {
        row["projectId"] = json!(project);
    }
    Ok(rows)
}

pub(super) fn observation(
    store: &Store,
    project: &str,
    trace: &str,
    id: &str,
) -> Result<Option<Observation>> {
    store.access(|conn| {
        let raw = conn
            .query_row(
                "SELECT data FROM observations WHERE project=?1 AND trace=?2 AND id=?3",
                params![project, trace, id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        raw.as_deref().map(decode).transpose()
    })
}

fn observation_wire(item: &Observation, project: &str, with_io: bool) -> Value {
    let mut data = item.public(project);
    data["internalModel"] = json!(item.model);
    data["internalModelId"] = item.metadata["pricingModelId"].clone();
    data["isRootObservation"] = json!(item.parent_id.is_none());
    data["totalTokens"] = json!(usage_total(&item.usage));
    data["inputUsage"] = json!(item.usage["input"].as_i64().unwrap_or(0));
    data["outputUsage"] = json!(item.usage["output"].as_i64().unwrap_or(0));
    data["totalUsage"] = json!(usage_total(&item.usage).unwrap_or(0));
    data["inputCost"] = item.cost["input"].clone();
    data["outputCost"] = item.cost["output"].clone();
    data["createdAt"] = json!(iso(item.start_ns));
    data["updatedAt"] = json!(iso(item.end_ns.max(item.start_ns)));
    data["providedUsageDetails"] = json!({});
    data["providedCostDetails"] = json!({});
    for field in [
        "promptId",
        "toolDefinitions",
        "toolCalls",
        "toolCallNames",
        "usagePricingTierId",
        "usagePricingTierName",
    ] {
        data[field] = Value::Null;
    }
    data["usagePricingTierId"] = item.metadata["pricingTierId"].clone();
    data["usagePricingTierName"] = item.metadata["pricingTierName"].clone();
    if !with_io {
        data.as_object_mut()
            .expect("observation object")
            .remove("input");
        data.as_object_mut()
            .expect("observation object")
            .remove("output");
    }
    compact_io(&mut data, None);
    data
}

pub(super) fn event_wire(item: &Observation, trace: &Trace, project: &str, with_io: bool) -> Value {
    let mut event = observation_wire(item, project, with_io);
    event["traceName"] = json!(trace.name);
    event["traceTags"] = json!(trace.tags);
    event["sessionId"] = json!(trace.session_id);
    event["userId"] = json!(trace.user_id);
    event["release"] = json!(trace.release);
    event["bookmarked"] = json!(false);
    event["public"] = json!(false);
    event["source"] = json!(trace.source);
    event["evaluatorId"] = trace.metadata["evaluatorId"].clone();
    event["evaluationRuleId"] = trace.metadata["evaluationRuleId"].clone();
    event
}

fn transcript_rows(store: &Store, project: &str, input: &Value) -> Result<Value> {
    const STRUCTURE_LIMIT: usize = 10_000;
    const CONTENT_LIMIT: usize = 1_000;
    let trace_id = required(input, "traceId")?;
    let context = required(input, "context")?;
    if !matches!(context, "session" | "other")
        || (!input["filter"].is_null() && (context == "other" || !input["filter"].is_array()))
    {
        return Err(fail("BAD_REQUEST", "Invalid transcript context"));
    }
    let trace = store
        .trace(project, trace_id)?
        .ok_or_else(|| fail("NOT_FOUND", "Trace not found"))?;
    let (mut observations, total) =
        store.observations(project, Some(trace_id), None, STRUCTURE_LIMIT, 0)?;
    if observations.is_empty() {
        observations.push(trace_observation(&trace));
    }
    let requested_filters = input["filter"]
        .as_array()
        .filter(|filters| !filters.is_empty());
    let root = if input["fallbackToRootIO"] == true {
        observations
            .iter()
            .find(|row| row.parent_id.is_none())
            .map(|row| transcript_observation(row, true))
    } else {
        None
    };
    let (structure, content) = if let Some(filters) = requested_filters {
        let filters = json!(
            filters
                .iter()
                .filter(|filter| filter["column"] != "traceName")
                .collect::<Vec<_>>()
        );
        let content = observations
            .iter()
            .filter(|row| includes(&event_wire(row, &trace, project, true), &filters))
            .take(CONTENT_LIMIT + 1)
            .map(|row| transcript_observation(row, true))
            .collect::<Vec<_>>();
        (Vec::new(), content)
    } else {
        let content = observations
            .iter()
            .filter(|row| matches!(row.kind.as_str(), "GENERATION" | "TOOL"))
            .take(CONTENT_LIMIT + 1)
            .map(|row| transcript_observation(row, true))
            .collect::<Vec<_>>();
        let structure = observations
            .iter()
            .map(|row| transcript_observation(row, false))
            .collect::<Vec<_>>();
        (structure, content)
    };
    let cutoff = total > STRUCTURE_LIMIT || content.len() > CONTENT_LIMIT;
    Ok(
        json!({"filtered":requested_filters.is_some(),"structure":structure,"root":root,
        "content":content.into_iter().take(CONTENT_LIMIT).collect::<Vec<_>>(),"cutoff":cutoff}),
    )
}

fn transcript_observation(row: &Observation, with_io: bool) -> Value {
    json!({"id":row.id,"traceId":row.trace_id,"name":row.name,"parentObservationId":row.parent_id,
        "type":row.kind,"startTime":iso(row.start_ns),"endTime":iso(row.end_ns),"level":row.level,
        "statusMessage":row.status_message,"input":with_io.then_some(&row.input),
        "output":with_io.then_some(&row.output),"metadata":with_io.then_some(&row.metadata)})
}

fn trace_observation(trace: &Trace) -> Observation {
    Observation {
        id: format!("t-{}", trace.id),
        trace_id: trace.id.clone(),
        kind: "SPAN".to_owned(),
        name: trace.name.clone(),
        level: "DEFAULT".to_owned(),
        environment: trace.environment.clone(),
        input: trace.input.clone(),
        output: trace.output.clone(),
        metadata: trace.metadata.clone(),
        usage: json!({}),
        cost: json!({}),
        start_ns: trace.start_ns,
        end_ns: trace.end_ns,
        version: trace.version.clone(),
        ..Observation::default()
    }
}

fn compact_io(data: &mut Value, verbosity: Option<&str>) {
    for key in ["input", "output", "metadata"] {
        if let Some(value) = data.get_mut(key) {
            if value.is_null() {
                continue;
            }
            let source = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            *value = match verbosity {
                Some("compact") => Value::Null,
                Some("truncated") => json!(source.chars().take(10_000).collect::<String>()),
                _ => json!(source),
            };
        }
    }
}

pub(super) fn trace_rows(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
    // Language-aware search and the original filter builder also operate on
    // serialized I/O/metadata. Keep the persisted data tied to this project.
    let (traces, _) = store.traces(project, &TraceFilter::default(), i64::MAX as usize, 0)?;
    let mut topics = super::topic_maps::names_by_trace(store, project, &input["filter"])?;
    Ok(traces
        .into_iter()
        .map(|trace| {
            let mut row = trace.public();
            row["projectId"] = json!(project);
            if let Some(names) = topics.remove(&trace.id) {
                row["topics"] = names;
            }
            row
        })
        .filter(|row| {
            matches_search(row, input)
                && includes(row, &input["filter"])
                && includes(row, &input["timestampFilter"])
        })
        .collect())
}

pub(super) fn event_rows(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
    event_rows_with_io(store, project, input, false)
}

pub(super) fn event_rows_with_io(
    store: &Store,
    project: &str,
    input: &Value,
    include_io: bool,
) -> Result<Vec<Value>> {
    let (observations, _) = store.observations(
        project,
        input["traceId"].as_str(),
        None,
        i64::MAX as usize,
        0,
    )?;
    let (traces, _) = store.traces(project, &TraceFilter::default(), i64::MAX as usize, 0)?;
    let traces: BTreeMap<_, _> = traces
        .iter()
        .map(|trace| (trace.id.as_str(), trace))
        .collect();
    let topics = super::topic_maps::names_by_trace(store, project, &input["filter"])?;
    Ok(observations
        .into_iter()
        .rev()
        .filter_map(|item| {
            let trace = traces.get(item.trace_id.as_str())?;
            if input["sessionId"]
                .as_str()
                .is_some_and(|id| trace.session_id.as_deref() != Some(id))
            {
                return None;
            }
            let mut row = event_wire(&item, trace, project, true);
            if trace.source == "Experiment"
                && input["filter"].as_array().is_some_and(|filters| {
                    filters.iter().any(|filter| {
                        filter["column"].as_str().is_some_and(|column| {
                            column.starts_with("experiment") || column == "isExperimentItemRootSpan"
                        })
                    })
                })
            {
                let context =
                    super::evaluation_rules::experiment_context(store, project, &trace.id).ok()?;
                row["experimentId"] = context["experimentId"].clone();
                row["experimentName"] = context["experimentName"].clone();
                row["experimentDatasetId"] = context["datasetId"].clone();
                row["isExperimentItemRootSpan"] =
                    json!(context.is_object() && item.parent_id.is_none());
            }
            if let Some(names) = topics.get(&trace.id) {
                row["topics"] = names.clone();
            }
            row["hasParentObservation"] = json!(item.parent_id.is_some());
            if matches_search(&row, input)
                && includes(&row, &input["filter"])
                && includes(&row, &input["startTimeFilter"])
                && input["isRootObservation"]
                    .as_bool()
                    .is_none_or(|expected| row["isRootObservation"] == expected)
                && input["hasParentObservation"]
                    .as_bool()
                    .is_none_or(|expected| row["hasParentObservation"] == expected)
            {
                if !include_io && let Some(fields) = row.as_object_mut() {
                    fields.remove("input");
                    fields.remove("output");
                }
                Some(row)
            } else {
                None
            }
        })
        .collect())
}

pub(super) fn session_rows(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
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

fn graph_nodes(rows: &[Observation], from: Option<i64>, to: Option<i64>) -> Vec<Value> {
    rows.iter()
        .filter_map(|row| {
            let milliseconds = row.start_ns.div_euclid(1_000_000);
            if from.is_some_and(|start| milliseconds < start.div_euclid(1_000_000))
                || to.is_some_and(|end| milliseconds > end.div_euclid(1_000_000))
            {
                return None;
            }
            let step = &row.metadata["langgraph_step"];
            let step = step.as_i64().or_else(|| step.as_str()?.parse().ok());
            let node = row.metadata["langgraph_node"].as_str().zip(step);
            if node.is_none() && row.kind == "EVENT" {
                return None;
            }
            let (node, step) = node.unwrap_or((&row.name, 0));
            Some(
                json!({"id":row.id,"traceId":row.trace_id,"node":node,"step":step,
                "parentObservationId":row.parent_id,"name":row.name,"startTime":iso(row.start_ns),
                "endTime":iso(row.end_ns),"observationType":row.kind}),
            )
        })
        .collect()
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

pub(super) fn serialize_session_costs(data: &mut Value) -> Vec<String> {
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

fn trace_filter_options(store: &Store, project: &str, rows: &[Value]) -> Result<Value> {
    let (scores, _) = store.scores(project, None, None, i64::MAX as usize, 0)?;
    let groups = |kind: &str| {
        scores
            .iter()
            .filter(|row| row["dataType"] == kind)
            .filter_map(|row| row["name"].as_str())
            .collect::<std::collections::BTreeSet<_>>()
    };
    Ok(json!({
        "name": options(rows, "name"), "tags": options(rows, "tags"), "users": options(rows, "userId"),
        "sessions": options(rows, "sessionId"), "scores_avg": groups("NUMERIC"), "score_booleans": groups("BOOLEAN"),
        "score_categories": groups("CATEGORICAL"),
    }))
}

fn event_filter_options(rows: &[Value]) -> Value {
    let mut values = Map::new();
    for column in [
        "name",
        "traceName",
        "model",
        "level",
        "type",
        "environment",
        "userId",
        "sessionId",
        "traceTags",
        "promptName",
        "version",
        "release",
    ] {
        values.insert(column.to_owned(), json!(options(rows, column)));
    }
    values.insert("approximateCount".to_owned(), json!(rows.len()));
    Value::Object(values)
}

fn options(rows: &[Value], column: &str) -> Vec<Value> {
    let mut counts = BTreeMap::new();
    for row in rows {
        let value = &row[column];
        if let Some(list) = value.as_array() {
            for text in list.iter().filter_map(Value::as_str) {
                *counts.entry(text).or_insert(0) += 1;
            }
        } else if let Some(text) = value.as_str() {
            *counts.entry(text).or_insert(0) += 1;
        }
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by_key(|(text, count)| (std::cmp::Reverse(*count), *text));
    counts
        .into_iter()
        .take(500)
        .map(|(value, count)| json!({ "value": value, "count": count }))
        .collect()
}

fn matches_search(row: &Value, input: &Value) -> bool {
    let Some(query) = input["searchQuery"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
    else {
        return true;
    };
    let query = query.to_lowercase();
    let search = input["searchType"].as_array();
    if search.is_none_or(Vec::is_empty) {
        return row.to_string().to_lowercase().contains(&query);
    }
    let search = search.expect("checked nonempty");
    [
        ["id", "traceId"].as_slice(),
        &["input", "output", "metadata"],
        &["name", "traceName", "userId", "sessionId", "tags"],
    ]
    .into_iter()
    .zip(["id", "io", "name"])
    .any(|(keys, kind)| {
        search.iter().any(|mode| {
            mode.as_str()
                .is_some_and(|text| text.eq_ignore_ascii_case(kind))
        }) && keys
            .iter()
            .any(|key| row[*key].to_string().to_lowercase().contains(&query))
    })
}

pub(super) fn includes(row: &Value, conditions: &Value) -> bool {
    conditions.as_array().is_none_or(|filters| {
        filters.iter().all(|filter| {
            let column = filter["column"].as_str().unwrap_or_default();
            let key = match column {
                "Timestamp" => "timestamp",
                "Start Time" => "startTime",
                "Created At" => "createdAt",
                "Name" => "name",
                "Tags" => "tags",
                "Environment" => "environment",
                "User ID" => "userId",
                "Session ID" => "sessionId",
                "Trace ID" => "traceId",
                other => other,
            };
            let operand = &filter["value"];
            let value = &row[key];
            let operator = filter["operator"].as_str().unwrap_or("=");
            if key == "topics" && filter["type"] == "categoryOptions" {
                let names = filter["key"]
                    .as_str()
                    .and_then(|facet| value[facet].as_array());
                let intersects = names
                    .zip(operand.as_array())
                    .is_some_and(|(names, requested)| {
                        requested.iter().any(|topic| names.contains(topic))
                    });
                return match operator {
                    "any of" => intersects,
                    "none of" => !intersects,
                    _ => false,
                };
            }
            if filter["type"] == "datetime" {
                return parse_time(value)
                    .zip(parse_time(operand))
                    .is_some_and(|(left, right)| compare(left.cmp(&right), operator));
            }
            if let (Some(values), Some(desired)) = (value.as_array(), operand.as_array()) {
                return match operator {
                    "any of" | "in" => desired.iter().any(|part| values.contains(part)),
                    "all of" => desired.iter().all(|part| values.contains(part)),
                    "none of" | "not in" => desired.iter().all(|part| !values.contains(part)),
                    _ => value == operand,
                };
            }
            if operator == "is null" {
                return value.is_null();
            }
            if operator == "is not null" {
                return !value.is_null();
            }
            let mut normalized = filter.clone();
            normalized["column"] = json!(key);
            matches_filters(row, &json!([normalized]))
        })
    })
}

fn compare(order: Ordering, operator: &str) -> bool {
    match operator {
        "=" => order.is_eq(),
        "!=" => !order.is_eq(),
        ">" => order.is_gt(),
        ">=" => order.is_ge(),
        "<" => order.is_lt(),
        "<=" => order.is_le(),
        _ => false,
    }
}

fn pagination(input: &Value) -> Result<(usize, usize)> {
    let page = input["page"].as_u64().unwrap_or(0);
    let limit = input["limit"].as_u64().unwrap_or(50);
    if limit == 0 || limit > 500 || page > 1_000_000 {
        bail!("Invalid pagination");
    }
    Ok((limit as usize, (page * limit) as usize))
}

pub(super) fn table_page(input: &Value) -> Value {
    let mut page = input.clone();
    page["page"] = json!(input["page"].as_u64().unwrap_or(1).saturating_sub(1));
    page
}

pub(super) fn paginate(mut rows: Vec<Value>, input: &Value) -> Result<Vec<Value>> {
    let (limit, offset) = pagination(input)?;
    sort_rows(&mut rows, &input["orderBy"]);
    Ok(rows.into_iter().skip(offset).take(limit).collect())
}

pub(super) fn sort_rows(rows: &mut [Value], order: &Value) {
    if let Some(column) = order["column"].as_str() {
        let descending = order["order"] == "DESC";
        rows.sort_by(|a, b| {
            let left = &a[column];
            let right = &b[column];
            let order = left
                .as_f64()
                .zip(right.as_f64())
                .map(|(a, b)| a.total_cmp(&b))
                .unwrap_or_else(|| left.as_str().cmp(&right.as_str()));
            if descending { order.reverse() } else { order }
        });
    }
}

fn observation_metrics(rows: &[Observation]) -> Value {
    let sum_token = |key: &str| {
        rows.iter()
            .filter_map(|item| item.usage[key].as_i64())
            .sum::<i64>()
    };
    json!({
        "observationCount": rows.len(), "inputUsage": sum_token("input"), "outputUsage": sum_token("output"),
        "totalUsage": rows.iter().filter_map(|item| usage_total(&item.usage)).sum::<i64>(),
        "totalCost": rows.iter().filter_map(|item| cost_total(&item.cost)).sum::<f64>(),
    })
}

pub(super) fn aggregate_scores(scores: Vec<Value>) -> Value {
    let mut buckets = BTreeMap::<String, Vec<_>>::new();
    for row in scores {
        if let (Some(name), Some(source), Some(kind)) = (
            row["name"].as_str(),
            row["source"].as_str(),
            row["dataType"].as_str(),
        ) {
            let name = name.replace(['-', '.'], "_");
            buckets
                .entry(format!("{name}-{source}-{kind}"))
                .or_default()
                .push(row);
        }
    }
    json!(
        buckets
            .into_iter()
            .filter_map(|(key, rows)| {
                let values: Vec<Value> = match rows[0]["dataType"].as_str() {
                    Some("NUMERIC") => rows
                        .iter()
                        .filter_map(|row| row["value"].as_f64().map(|number| json!(number)))
                        .collect(),
                    Some("BOOLEAN") => rows
                        .iter()
                        .filter_map(|row| {
                            let value = row["value"]
                                .as_bool()
                                .or_else(|| row["value"].as_f64().map(|value| value == 1.0));
                            row["stringValue"]
                                .as_str()
                                .or_else(|| value.map(|value| if value { "True" } else { "False" }))
                                .map(|text| json!(text))
                        })
                        .collect(),
                    Some("CATEGORICAL") => rows
                        .iter()
                        .filter_map(|row| row["stringValue"].as_str().map(|text| json!(text)))
                        .collect(),
                    _ => return None,
                };
                if values.is_empty() {
                    return None;
                }
                let data = if rows[0]["dataType"] == "NUMERIC" {
                    let average =
                        values.iter().filter_map(Value::as_f64).sum::<f64>() / values.len() as f64;
                    json!({ "type": "NUMERIC", "values": values, "average": average })
                } else {
                    json!({ "type": "CATEGORICAL", "values": values })
                };
                Some((key, data))
            })
            .collect::<Map<String, Value>>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Record;

    #[tokio::test]
    async fn session_detail_keeps_legacy_traces_graph_parents_and_project_scope() {
        let store = Store::memory().unwrap();
        let start = 1_765_000_000_000_000_000;
        let first = Trace {
            id: "one".to_owned(),
            name: "First".to_owned(),
            session_id: Some("same-session".to_owned()),
            start_ns: start,
            end_ns: start + 2_000_000,
            ..Trace::default()
        };
        let legacy = Trace {
            id: "two".to_owned(),
            name: "Legacy".to_owned(),
            start_ns: start + 2_000_000,
            ..first.clone()
        };
        let parent = Observation {
            id: "parent".to_owned(),
            trace_id: first.id.clone(),
            name: "Parent".to_owned(),
            kind: "SPAN".to_owned(),
            start_ns: start,
            ..Observation::default()
        };
        let child = Observation {
            id: "child".to_owned(),
            parent_id: Some(parent.id.clone()),
            name: "Child".to_owned(),
            kind: "GENERATION".to_owned(),
            start_ns: start + 1_000_000,
            input: json!([{"role":"user","content":"Test input"}]),
            output: json!([{"role":"assistant","content":"Test response"}]),
            metadata: json!({"langgraph_node":"generate","langgraph_step":3}),
            ..parent.clone()
        };
        let records = [
            Record {
                trace: first.clone(),
                observation: Some(parent),
                root: true,
            },
            Record {
                trace: first.clone(),
                observation: Some(child),
                root: false,
            },
            Record {
                trace: legacy,
                observation: None,
                root: true,
            },
        ];
        store.ingest("local", &records).unwrap();
        let other = store.create_project("Another project").unwrap();
        store.ingest(&other.id, &records[..1]).unwrap();
        store
            .put_score(
                "local",
                json!({"id":"rating","traceId":"one","name":"quality","value":1}),
            )
            .unwrap();
        let mut correction = json!({
            "procedure":"scores.upsertCorrection",
            "input":{"projectId":"local","traceId":"one","observationId":"child",
                "id":"fix","value":"replacement","timestamp":iso(start)}
        });
        let created = crate::langfuse::request(&store, &correction).await.unwrap();
        assert_eq!(created["data"]["id"], "fix");
        assert_eq!(created["data"]["timestamp"], iso(start));
        correction["input"]["id"] = json!("another-id");
        correction["input"]["value"] = json!("updated replacement");
        let updated = crate::langfuse::request(&store, &correction).await.unwrap();
        assert_eq!(updated["data"]["id"], "fix");
        assert_eq!(updated["data"]["createdAt"], created["data"]["createdAt"]);
        correction["input"]["projectId"] = json!(other.id);
        let denied = crate::langfuse::request(&store, &correction).await.unwrap();
        assert_eq!(denied["error"]["code"], "NOT_FOUND");
        store
            .put_score(
                &other.id,
                json!({"id":"private","traceId":"one","name":"private","value":0}),
            )
            .unwrap();

        let read = crate::langfuse::request(
            &store,
            &json!({
                "procedure":"sessions.observationsForSessionFromEvents",
                "input":{"projectId":"local","sessionId":"same-session"},
            }),
        )
        .await
        .unwrap();
        assert_eq!(read["data"]["observations"][0]["id"], "parent");
        assert_eq!(
            read["data"]["observations"][1]["parentObservationId"],
            "parent"
        );
        assert_eq!(read["data"]["observations"][2]["id"], "t-two");
        assert_eq!(read["data"]["observations"][2]["traceName"], "Legacy");
        assert_eq!(read["data"]["scores"].as_array().unwrap().len(), 1);
        assert_eq!(read["data"]["corrections"][0]["id"], "fix");
        assert_eq!(read["data"]["corrections"][0]["projectId"], "local");
        assert_eq!(
            read["data"]["corrections"][0]["longStringValue"],
            "updated replacement"
        );
        assert!(
            read["dates"]
                .as_array()
                .unwrap()
                .contains(&json!("observations.1.startTime"))
        );

        let graph = crate::langfuse::request(
            &store,
            &json!({
                "procedure":"sessions.agentGraphDataForSessionFromEvents",
                "input":{"projectId":"local","sessionId":"same-session",
                    "minStartTime":iso(start),"maxStartTime":iso(start + 1_000_000)},
            }),
        )
        .await
        .unwrap();
        assert_eq!(graph["data"].as_array().unwrap().len(), 2);
        assert_eq!(graph["data"][1]["traceId"], "one");
        assert_eq!(graph["data"][1]["node"], "generate");
        assert_eq!(graph["data"][1]["step"], 3);
        assert_eq!(graph["dates"], json!([]));

        let transcript = crate::langfuse::request(&store, &json!({
            "procedure":"events.transcriptByTraceId",
            "input":{"projectId":"local","traceId":"one","context":"other","fallbackToRootIO":true},
        })).await.unwrap();
        assert_eq!(transcript["data"]["structure"].as_array().unwrap().len(), 2);
        assert_eq!(transcript["data"]["root"]["id"], "parent");
        assert_eq!(transcript["data"]["structure"][1]["input"], Value::Null);
        assert_eq!(
            transcript["data"]["content"][0]["output"][0]["content"],
            "Test response"
        );
        let topics_transcript = crate::langfuse::request(
            &store,
            &json!({
                "procedure":"events.topicsTranscriptByTraceId",
                "input":{"projectId":"local","traceId":"one"}
            }),
        )
        .await
        .unwrap();
        assert_eq!(topics_transcript["data"]["hasContent"], true);
        assert_eq!(
            topics_transcript["data"]["text"].as_str(),
            crate::topics::trace_content(&store, "local", &first)
                .unwrap()
                .as_deref()
        );
    }

    #[tokio::test]
    async fn trace_correction_accepts_a_null_observation_id() {
        let store = Store::memory().unwrap();
        store
            .ingest(
                "local",
                &[Record {
                    trace: Trace {
                        id: "trace".to_owned(),
                        ..Default::default()
                    },
                    observation: None,
                    root: true,
                }],
            )
            .unwrap();
        let mut request = json!({
            "procedure":"scores.upsertCorrection",
            "input":{"projectId":"local","traceId":"trace","observationId":null,
                "id":"trace-fix","value":"trace replacement","timestamp":"2026-09-01T12:00:00Z"},
        });
        let saved = crate::langfuse::request(&store, &request).await.unwrap();
        assert_eq!(saved["data"]["id"], "trace-fix", "{saved}");
        assert!(saved["data"]["observationId"].is_null());

        let input = request["input"].as_object_mut().unwrap();
        input.remove("observationId");
        input.insert("id".to_owned(), json!("another-id"));
        input.insert("value".to_owned(), json!("updated trace replacement"));
        let updated = crate::langfuse::request(&store, &request).await.unwrap();
        assert_eq!(updated["data"]["id"], "trace-fix");
        assert_eq!(
            updated["data"]["longStringValue"],
            "updated trace replacement"
        );
        let read = crate::langfuse::request(
            &store,
            &json!({
                "procedure":"events.scoresForTrace",
                "input":{"projectId":"local","traceId":"trace"},
            }),
        )
        .await
        .unwrap();
        assert_eq!(read["data"][0]["projectId"], "local");
        assert_eq!(read["data"][0]["id"], "trace-fix");
        assert!(read["data"][0]["observationId"].is_null());
        assert_eq!(
            read["data"][0]["longStringValue"],
            "updated trace replacement"
        );

        request["input"]["observationId"] = json!(42);
        let invalid = crate::langfuse::request(&store, &request).await.unwrap();
        assert_eq!(invalid["error"]["code"], "BAD_REQUEST");
    }

    #[tokio::test]
    async fn session_costs_follow_the_list_and_detail_contracts() {
        let store = Store::memory().unwrap();
        let start = 1_765_000_000_000_000_000;
        for (id, cost) in [
            (
                "paid",
                json!({"input_cached":0.125,"output":0.125,"provider_OUTPUT_audio":0.125,"total":0.375}),
            ),
            ("unpriced", Value::Null),
        ] {
            store
                .ingest(
                    crate::store::DEFAULT_PROJECT,
                    &[crate::model::Record {
                        trace: Trace {
                            id: id.to_owned(),
                            session_id: Some(id.to_owned()),
                            start_ns: start,
                            ..Default::default()
                        },
                        observation: Some(Observation {
                            id: "generation".to_owned(),
                            trace_id: id.to_owned(),
                            kind: "GENERATION".to_owned(),
                            start_ns: start,
                            cost,
                            ..Default::default()
                        }),
                        root: false,
                    }],
                )
                .unwrap();
        }
        for procedure in ["sessions.metrics", "sessions.metricsFromEvents"] {
            let result = super::super::request(&store, &json!({
                "procedure":procedure,"input":{"projectId":crate::store::DEFAULT_PROJECT,"sessionIds":["paid","unpriced"]}
            })).await.unwrap();
            assert_eq!(result["data"][0]["inputCost"], "0.125");
            assert_eq!(result["data"][0]["outputCost"], "0.25");
            assert_eq!(result["data"][0]["totalCost"], "0.375");
            assert_eq!(result["data"][1]["totalCost"], "0");
            assert_eq!(
                result["decimals"],
                json!([
                    "0.inputCost",
                    "0.outputCost",
                    "0.totalCost",
                    "1.inputCost",
                    "1.outputCost",
                    "1.totalCost"
                ])
            );
            assert!(
                result["dates"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("0.minTimestamp"))
            );
        }
        for procedure in [
            "sessions.byIdWithScores",
            "sessions.byIdWithScoresFromEvents",
        ] {
            let result = super::super::request(&store, &json!({
                "procedure":procedure,"input":{"projectId":crate::store::DEFAULT_PROJECT,"sessionId":"paid"}
            })).await.unwrap();
            assert_eq!(result["data"]["totalCost"], 0.375);
            assert_eq!(result["decimals"], json!([]));
        }
    }
}
