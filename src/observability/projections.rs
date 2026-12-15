//! Project-scoped event and trace data shared by views, exports and evaluators.
use crate::{
    model::{Observation, Trace, TraceFilter, cost_total, iso, usage_total},
    shared::query::{includes, matches_search},
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub(crate) fn trace_scores(store: &Store, project: &str, trace: &str) -> Result<Vec<Value>> {
    let (mut rows, _) = store.scores(project, Some(trace), None, i64::MAX as usize, 0)?;
    for row in &mut rows {
        row["projectId"] = json!(project);
    }
    Ok(rows)
}

pub(crate) fn observation(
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

fn tool_json(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "{}".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
    }
}

// The desktop joins these arrays by position. Evaluators in Rust still read
// the original named objects from metadata, including older agents' `args`.
pub(super) fn project_tool_calls(data: &mut Value, metadata: &Value) {
    let Some(calls) = metadata["toolCalls"].as_array() else {
        return;
    };
    let mut names = Vec::with_capacity(calls.len());
    let mut entries = Vec::with_capacity(calls.len());
    for (index, call) in calls.iter().enumerate() {
        let Some(name) = call["name"].as_str() else {
            continue;
        };
        names.push(Value::String(name.to_owned()));
        let entry = json!({
            "id": call["id"].as_str().unwrap_or_default(),
            "arguments": tool_json(call.get("arguments").or_else(|| call.get("args"))),
            "type": call["type"].as_str().unwrap_or("function"),
            "index": call["index"].as_u64().unwrap_or(index as u64),
        });
        entries.push(Value::String(entry.to_string()));
    }
    data["toolCalls"] = Value::Array(entries);
    data["toolCallNames"] = Value::Array(names);
}

// Cost components are disjoint even when their token counters overlap.
// Keep a missing component distinct from an explicitly free one.
pub(super) fn component_cost(cost: &Value, kind: &str) -> Option<f64> {
    cost.as_object()?
        .iter()
        .filter(|(key, _)| key.to_ascii_lowercase().contains(kind))
        .filter_map(|(_, value)| value.as_f64())
        .reduce(|a, b| a + b)
}

pub(crate) fn observation_wire(item: &Observation, project: &str, with_io: bool) -> Value {
    let mut data = item.public(project);
    data["internalModel"] = json!(item.model);
    data["internalModelId"] = item.metadata["pricingModelId"].clone();
    data["isRootObservation"] = json!(item.parent_id.is_none());
    data["totalTokens"] = json!(usage_total(&item.usage));
    data["inputUsage"] = json!(item.usage["input"].as_i64().unwrap_or(0));
    data["outputUsage"] = json!(item.usage["output"].as_i64().unwrap_or(0));
    data["totalUsage"] = json!(usage_total(&item.usage).unwrap_or(0));
    data["inputCost"] = json!(component_cost(&item.cost, "input"));
    data["outputCost"] = json!(component_cost(&item.cost, "output"));
    data["createdAt"] = json!(iso(item.start_ns));
    data["updatedAt"] = json!(iso(item.end_ns.max(item.start_ns)));
    data["providedUsageDetails"] = json!({});
    data["providedCostDetails"] = json!({});
    for field in ["promptId", "toolDefinitions", "toolCalls", "toolCallNames"] {
        data[field] = Value::Null;
    }
    project_tool_calls(&mut data, &item.metadata);
    if let Some(tools) = item.metadata["tools"].as_array() {
        let mut definitions = Map::new();
        for tool in tools {
            let function = tool.get("function").unwrap_or(tool);
            if let Some(name) = function["name"].as_str() {
                let definition = json!({
                    "description": function["description"].as_str().unwrap_or_default(),
                    "parameters": tool_json(function.get("parameters")),
                });
                definitions.insert(name.to_owned(), Value::String(definition.to_string()));
            }
        }
        data["toolDefinitions"] = Value::Object(definitions);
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

pub(crate) fn event_wire(item: &Observation, trace: &Trace, project: &str, with_io: bool) -> Value {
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
    event["ruleId"] = trace.metadata["evaluationRuleId"].clone();
    event
}

pub(super) fn trace_observation(trace: &Trace) -> Observation {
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

pub(crate) fn compact_io(data: &mut Value, verbosity: Option<&str>) {
    let mut hide_tools = verbosity == Some("compact");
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
                Some("truncated") => {
                    let preview = source.chars().take(10_000).collect::<String>();
                    hide_tools |= key == "metadata" && preview.len() < source.len();
                    Value::String(preview)
                }
                _ => json!(source),
            };
        }
    }
    if hide_tools {
        hide_tool_fields(data);
    }
}

// Omit projected copies when the source metadata was withheld or cut.
// Cutting the serialized arguments themselves would leave invalid JSON.
pub(super) fn hide_tool_fields(data: &mut Value) {
    for field in ["toolDefinitions", "toolCalls", "toolCallNames"] {
        if let Some(value) = data.get_mut(field) {
            *value = Value::Null;
        }
    }
}

pub(crate) fn trace_rows(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
    // Language-aware search and the original filter builder also operate on
    // serialized I/O/metadata. Keep the persisted data tied to this project.
    let (traces, _) = store.traces(project, &TraceFilter::default(), i64::MAX as usize, 0)?;
    let mut topics = crate::topics::names_by_trace(store, project, &input["filter"])?;
    Ok(traces
        .into_iter()
        .map(|trace| {
            let mut row = trace.public();
            row["projectId"] = json!(project);
            if trace.metadata["evaluationRuleId"].is_string() {
                row["ruleId"] = trace.metadata["evaluationRuleId"].clone();
                row["isRootObservation"] = json!(true);
            }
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

pub(crate) fn event_rows(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
    event_rows_with_io(store, project, input, false)
}

pub(crate) fn event_rows_with_io(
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
    let topics = crate::topics::names_by_trace(store, project, &input["filter"])?;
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
            if input["filter"].as_array().is_some_and(|filters| {
                filters.iter().any(|filter| {
                    filter["column"].as_str().is_some_and(|column| {
                        column.starts_with("experiment") || column == "isExperimentItemRootSpan"
                    })
                })
            }) {
                let context = store.experiment_context(project, &item).ok()?;
                row["experimentId"] = context["experimentId"].clone();
                row["experimentName"] = context["experimentName"].clone();
                row["experimentDatasetId"] = context["datasetId"].clone();
                row["isExperimentItemRootSpan"] = json!(context["isRoot"] == true);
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

pub(crate) fn graph_nodes(rows: &[Observation], from: Option<i64>, to: Option<i64>) -> Vec<Value> {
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

pub(crate) fn trace_filter_options(store: &Store, project: &str, rows: &[Value]) -> Result<Value> {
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

pub(super) fn event_filter_options(rows: &[Value]) -> Value {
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

pub(crate) fn options(rows: &[Value], column: &str) -> Vec<Value> {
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

pub(crate) fn observation_metrics(rows: &[Observation]) -> Value {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_input_cost_is_part_of_the_displayed_cost_but_tokens_are_already_inclusive() {
        let item = Observation {
            usage: json!({"input":60_000,"input_cached":50_000}),
            cost: json!({"input":0.001,"input_cached":0.0005,"total":0.0015}),
            ..Default::default()
        };
        let row = event_wire(&item, &Trace::default(), "local", false);
        assert_eq!(row["inputCost"], 0.0015);
        assert_eq!(row["totalCost"], 0.0015);
        assert_eq!(row["costDetails"], item.cost);
        assert_eq!(row["inputUsage"], 60_000);
        assert_eq!(row["totalUsage"], 60_000);
    }

    #[test]
    fn observation_costs_distinguish_absent_from_zero_and_include_provider_components() {
        let mut item = Observation {
            cost: json!({"total":0.0}),
            ..Default::default()
        };
        let missing = observation_wire(&item, "local", true);
        assert!(missing["inputCost"].is_null() && missing["outputCost"].is_null());
        item.cost = json!({"input_cache_write":0.0,"output":0.125,"provider_OUTPUT_audio":0.125});
        let priced = observation_wire(&item, "local", true);
        assert_eq!(priced["inputCost"], 0.0);
        assert_eq!(priced["outputCost"], 0.25);
    }
}
