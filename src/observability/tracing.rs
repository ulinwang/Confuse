use super::projections::{
    compact_io, event_filter_options, event_rows, event_wire, graph_nodes, observation,
    observation_metrics, observation_wire, project_tool_calls, trace_filter_options,
    trace_observation, trace_rows, trace_scores,
};
use crate::{
    model::{Observation, TraceFilter, iso, now_ns, parse_time},
    scores::aggregate_scores,
    shared::{
        fail,
        query::{includes, paginate, pagination, table_page},
        required,
    },
    store::Store,
};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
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
            let verbosity = input["verbosity"].as_str();
            compact_io(&mut wire, verbosity);
            if name == "traces.byIdWithObservationsAndScores" {
                let observations = store.observations(project, Some(id), None, 10_000, 0)?.0;
                wire["observations"] = json!(
                    observations
                        .iter()
                        .map(|item| {
                            let mut data = observation_wire(item, project, false);
                            if verbosity.is_some() {
                                compact_io(&mut data, verbosity);
                            }
                            data
                        })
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
                        project_tool_calls(&mut value, &observation.metadata);
                    }
                    if name == "events.experimentBatchIO" {
                        let context = store.experiment_context(project, &observation)?;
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
        "events.getSdkVersionInfo" => {
            let recent = now_ns() - 7 * 86_400_000_000_000;
            store.access(|conn| {
                Ok(json!({"isOtel":conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM traces WHERE project=?1 AND source='SDK' AND start_ns>=?2)",
                    params![project,recent], |row|row.get::<_,bool>(0),
                )?}))
            })?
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Record, Trace};

    #[test]
    fn tool_fields_preserve_order_and_follow_io_options() -> Result<()> {
        let store = Store::memory()?;
        let metadata = json!({
            "tools":[{"type":"function","function":{"name":"lookup","description":"Find","parameters":{"type":"object"}}}],
            "toolCalls":[
                {"id":"first","name":"lookup","arguments":{"n":1},"type":"function","index":0},
                {"name":"lookup","args":{"n":2}}
            ]
        });
        store.ingest(
            "local",
            &[Record {
                trace: Trace {
                    id: "source".into(),
                    ..Default::default()
                },
                observation: Some(Observation {
                    id: "span".into(),
                    trace_id: "source".into(),
                    metadata,
                    ..Default::default()
                }),
                root: true,
            }],
        )?;
        let id = json!({"traceId":"source","observationId":"span"});
        let mut detail = request(&store, "local", "observations.byId", &id)?;
        let parse = |entry: &Value| serde_json::from_str::<Value>(entry.as_str().unwrap()).unwrap();
        let definition = parse(&detail["toolDefinitions"]["lookup"]);
        assert_eq!(definition["description"], "Find");
        assert_eq!(parse(&definition["parameters"]), json!({"type":"object"}));
        assert_eq!(detail["toolCallNames"], json!(["lookup", "lookup"]));
        let first = parse(&detail["toolCalls"][0]);
        assert_eq!(
            first,
            json!({"id":"first","arguments":"{\"n\":1}","type":"function","index":0})
        );
        let second = parse(&detail["toolCalls"][1]);
        assert_eq!(second["index"], 1);
        assert_eq!(parse(&second["arguments"]), json!({"n":2}));
        let mut batch = json!({"observations":[{"id":"span","traceId":"source"}]});
        let plain = request(&store, "local", "events.batchIO", &batch)?;
        assert!(plain[0].get("toolCalls").is_none() && plain[0].get("toolCallNames").is_none());
        batch["includeToolCalls"] = json!(true);
        for method in ["events.batchIO", "events.experimentBatchIO"] {
            let rows = request(&store, "local", method, &batch)?;
            assert_eq!(rows[0]["toolCalls"], detail["toolCalls"]);
            assert_eq!(rows[0]["toolCallNames"], detail["toolCallNames"]);
        }
        detail["metadata"] = json!("x".repeat(10_001));
        for mode in ["compact", "truncated"] {
            let mut preview = detail.clone();
            compact_io(&mut preview, Some(mode));
            for field in ["toolDefinitions", "toolCalls", "toolCallNames"] {
                assert!(preview[field].is_null());
            }
        }
        let compact = request(
            &store,
            "local",
            "traces.byIdWithObservationsAndScores",
            &json!({"traceId":"source","verbosity":"compact"}),
        )?;
        let nested = &compact["observations"][0];
        assert_eq!(nested["id"], "span");
        for field in ["metadata", "toolDefinitions", "toolCalls", "toolCallNames"] {
            assert!(nested[field].is_null());
        }
        Ok(())
    }

    #[test]
    fn truncated_trace_and_session_previews_hide_projected_tool_arguments() -> Result<()> {
        let store = Store::memory()?;
        store.ingest(
            "local",
            &[Record {
                trace: Trace {
                    id: "source".into(),
                    session_id: Some("session".into()),
                    ..Default::default()
                },
                observation: Some(Observation {
                    id: "span".into(),
                    trace_id: "source".into(),
                    metadata: json!({
                        "prefix": "x".repeat(10_001),
                        "toolCalls":[{"name":"lookup","arguments":{"value":"private"}}],
                        "tools":[{"name":"lookup"}]
                    }),
                    ..Default::default()
                }),
                root: true,
            }],
        )?;
        let input = json!({"traceId":"source","sessionId":"session","verbosity":"truncated"});
        let trace = request(
            &store,
            "local",
            "traces.byIdWithObservationsAndScores",
            &input,
        )?;
        let session = super::super::sessions::request(
            &store,
            "local",
            "sessions.observationsForTraceFromEvents",
            &input,
        )?;
        assert_eq!(session[0]["metadataTruncated"], true);
        for row in [&trace["observations"][0], &session[0]] {
            assert_eq!(row["id"], "span");
            assert!(!row.to_string().contains("private"));
            for field in ["toolDefinitions", "toolCalls", "toolCallNames"] {
                assert!(row[field].is_null());
            }
        }
        Ok(())
    }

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
            let result = crate::langfuse::request(&store, &json!({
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
            let result = crate::langfuse::request(&store, &json!({
                "procedure":procedure,"input":{"projectId":crate::store::DEFAULT_PROJECT,"sessionId":"paid"}
            })).await.unwrap();
            assert_eq!(result["data"]["totalCost"], 0.375);
            assert_eq!(result["decimals"], json!([]));
        }
    }
}
