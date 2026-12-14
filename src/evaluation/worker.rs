use super::{
    INTERNAL_SOURCE,
    rules::{BACKFILLS, EXPERIMENT, Job, RULES, visible},
    runs,
};
use crate::{
    model::{Trace, now_ns, stable_id},
    observability::projections::{event_wire, observation},
    shared::query::includes,
    shared::required,
    store::{Store, decode},
};
use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};
use tokio::task::JoinSet;

// Fairly schedule projects, but never overlap two scans of the same project.
// Each pass owns a bounded slice of a job. Dropping the worker cancels its children.
pub(crate) async fn worker(store: Store) {
    let mut timer = tokio::time::interval(std::time::Duration::from_secs(3));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while runs::recover_interrupted(&store).is_err() {
        timer.tick().await;
    }
    let mut tasks = JoinSet::new();
    let mut active = std::collections::BTreeSet::new();
    let mut cursor = 0;
    loop {
        timer.tick().await;
        while let Some(result) = tasks.try_join_next() {
            if let Ok(id) = result {
                active.remove(&id);
            }
        }
        let Ok(projects) = store.projects() else {
            continue;
        };
        for _ in 0..projects.len() {
            if tasks.len() >= 4 {
                break;
            }
            cursor %= projects.len();
            let id = projects[cursor].id.clone();
            cursor += 1;
            if !active.insert(id.clone()) {
                continue;
            }
            let store = store.clone();
            tasks.spawn(async move {
                process_project(&store, &id).await;
                id
            });
        }
    }
}

async fn process_project(store: &Store, project: &str) {
    if let Ok(rules) = store.resources(project, RULES) {
        for rule in rules
            .into_iter()
            .filter(|rule| visible(rule) && rule["enabled"] == true)
        {
            let _ = poll(store, project, &rule, now_ns() - 10_000_000_000).await;
        }
    }
    if let Ok(jobs) = store.resources(project, BACKFILLS) {
        for job in jobs.into_iter().filter(|job| job["status"] == "QUEUED") {
            let _ = process_batch(store, project, &job).await;
        }
    }
}

async fn poll(store: &Store, project: &str, rule: &Value, until: i64) -> Result<()> {
    let since = rule["scanFromNs"]
        .as_i64()
        .context("Rule cursor is missing")?;
    let after = rule["scanFromId"].as_str().unwrap_or_default();
    let id = required(rule, "id")?;
    let ready = store.access(|conn| {
        let mut query = conn.prepare("SELECT data,received_ns FROM traces WHERE project=?1 AND
            (received_ns,id)>(?2,?3) AND received_ns<=?4 AND source<>?5 ORDER BY received_ns,id LIMIT 12")?;
        query.query_map(params![project,since,after,until,INTERNAL_SOURCE], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?)))?
            .map(|row| {let (data,time)=row?; Ok((decode::<Trace>(&data)?,time))}).collect::<Result<Vec<_>>>()
    })?;
    for (trace, received) in ready {
        evaluate_trace(store, project, rule, &trace).await?;
        let active = store.access(|conn| {
            Ok(conn.execute(
                "UPDATE resources SET data=json_set(data,
            '$.scanFromNs',?4,'$.scanFromId',?5) WHERE project=?1 AND kind=?2 AND id=?3
            AND json_extract(data,'$.enabled')=1 AND json_extract(data,'$.updatedAt')=?6
            AND json_extract(data,'$.revision') IS ?7",
                params![
                    project,
                    RULES,
                    id,
                    received,
                    trace.id,
                    rule["updatedAt"].as_str(),
                    rule["revision"].as_str()
                ],
            )? == 1)
        })?;
        if !active {
            break;
        }
    }
    Ok(())
}

async fn evaluate_trace(store: &Store, project: &str, rule: &Value, trace: &Trace) -> Result<()> {
    let (observations, _) =
        store.observations(project, Some(&trace.id), None, i64::MAX as usize, 0)?;
    for observation in observations {
        // SDK observations can also carry experiment references.
        let experiment = store.experiment_context(project, &observation)?;
        if rule["targetObject"] == EXPERIMENT && experiment["isRoot"] != true {
            continue;
        }
        let row = evaluation_sample(&observation, trace, project, &experiment);
        if !includes(&row, &rule["filter"]) {
            continue;
        }
        evaluate_sample(store, project, Job::Live(rule), &row).await?;
    }
    Ok(())
}

pub(super) fn evaluation_sample(
    observation: &crate::model::Observation,
    trace: &Trace,
    project: &str,
    experiment: &Value,
) -> Value {
    let mut row = event_wire(observation, trace, project, true);
    row["toolCalls"] = observation.metadata["toolCalls"].clone();
    row["experimentDatasetId"] = experiment["datasetId"].clone();
    row["experimentId"] = experiment["experimentId"].clone();
    row["experimentName"] = experiment["experimentName"].clone();
    row["experimentItemId"] = experiment["itemId"].clone();
    row["isExperimentItemRootSpan"] = json!(experiment["isRoot"] == true);
    row["experimentItemExpectedOutput"] = experiment["expectedOutput"].clone();
    row["experimentItemMetadata"] = experiment["metadata"].clone();
    row
}

async fn evaluate_sample(store: &Store, project: &str, job: Job<'_>, sample: &Value) -> Result<()> {
    let row = job.row();
    let id = required(row, "id")?;
    let trace_id = required(sample, "traceId")?;
    let observation_id = required(sample, "id")?;
    let target = stable_id(&[trace_id, observation_id], 16);
    let fraction = u32::from_str_radix(&stable_id(&[id, &target], 4), 16)? as f64 / 4_294_967_296.;
    if fraction >= row["sampling"].as_f64().unwrap_or_default() {
        return Ok(());
    }
    for assignment in row["assignments"].as_array().into_iter().flatten() {
        runs::evaluate_target(store, project, job, assignment, sample, &target).await?;
    }
    Ok(())
}

async fn process_batch(store: &Store, project: &str, job: &Value) -> Result<()> {
    let id = required(job, "id")?;
    let cursor = job["processed"].as_u64().unwrap_or(0) as usize;
    let targets = job["targets"]
        .as_array()
        .context("Batch targets are missing")?;
    let mut processed = cursor;
    for reference in targets.iter().skip(cursor).take(12) {
        let trace_id = required(reference, "traceId")?;
        let observation_id = required(reference, "id")?;
        if let (Some(trace), Some(observation)) = (
            store.trace(project, trace_id)?,
            observation(store, project, trace_id, observation_id)?,
        ) {
            let context = store.experiment_context(project, &observation)?;
            let row = evaluation_sample(&observation, &trace, project, &context);
            evaluate_sample(store, project, Job::Backfill(job), &row).await?;
        }
        processed += 1;
    }
    store.put_resource(
        project,
        BACKFILLS,
        json!({"id":id,"processed":processed,
        "status":if processed >= targets.len() {"COMPLETED"} else {"QUEUED"},
        "finishedAt":(processed >= targets.len()).then(|| crate::model::iso(now_ns()))}),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        langfuse,
        model::{Observation, Record},
        store::DEFAULT_PROJECT,
    };
    use axum::{Json, Router, routing::post};
    use uuid::Uuid;

    fn rule_query(id: &Value) -> Value {
        json!({"projectId":DEFAULT_PROJECT, "filter":[
            {"column":"ruleId","type":"stringOptions","operator":"any of","value":[id]},
            {"column":"environment","type":"stringOptions","operator":"any of",
                "value":["langfuse-code-eval","langfuse-llm-as-a-judge","confuse-plugin-eval"]},
            {"column":"isRootObservation","type":"boolean","operator":"=","value":true}
        ]})
    }

    #[tokio::test]
    async fn sdk_experiment_rules_use_only_the_reference_bound_to_each_observation() -> Result<()> {
        use crate::evaluation::{catalog, rules};
        use crate::observability::projections::event_rows;
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let source = r#"function evaluate(ctx){return {scores:[{name:"Exact",dataType:"BOOLEAN",
            value:ctx.observation.output===ctx.experiment.itemExpectedOutput}]}}"#;
        let evaluator = catalog::save(
            &store,
            project,
            &json!({
                "name":"Exact","definition":{"type":"CODE","sourceCodeLanguage":"TYPESCRIPT",
                "sourceCode":source,"sourceJavaScript":source}
            }),
            false,
        )?;
        let rule = rules::change(
            &store,
            project,
            "create",
            &json!({
                "name":"SDK experiment","enabled":true,"sampling":1,"filter":[],"targetObject":"experiment",
                "evaluatorAssignments":[{"evaluatorId":evaluator}]
            }),
        )?;
        let now = now_ns();
        let trace = Trace {
            id: "sdk".into(),
            source: "SDK".into(),
            start_ns: now,
            received_ns: now,
            ..Default::default()
        };
        store.put_resource(
            project,
            "experiments",
            json!({"id":"exp","datasetId":"dataset"}),
        )?;
        for id in ["first", "second", "unrelated"] {
            store.ingest(
                project,
                &[Record {
                    trace: trace.clone(),
                    observation: Some(Observation {
                        id: id.into(),
                        trace_id: trace.id.clone(),
                        output: json!(id),
                        start_ns: now,
                        ..Default::default()
                    }),
                    root: true,
                }],
            )?;
            if id != "unrelated" {
                store.put_resource(
                    project,
                    "experiment-items",
                    json!({
                        "id":id,"experimentId":"exp","datasetItemId":id,"traceId":trace.id,
                        "observationId":id,"expectedOutput":id
                    }),
                )?;
            }
        }
        let filtered = event_rows(
            &store,
            project,
            &json!({"filter":[
                {"type":"boolean","column":"isExperimentItemRootSpan","operator":"=","value":true}
            ]}),
        )?;
        assert_eq!(filtered.len(), 2);
        poll(&store, project, &rule, now + 1).await?;
        let (scores, count) = store.scores(project, Some("sdk"), None, 10, 0)?;
        assert_eq!(count, 2);
        for id in ["first", "second"] {
            assert!(
                scores
                    .iter()
                    .any(|s| s["observationId"] == id && s["value"] == 1)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_code_executions_are_queryable_only_for_their_own_rule() -> Result<()> {
        use crate::evaluation::{catalog, rules};
        use crate::observability::projections::{event_rows, trace_rows};
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let source = "function evaluate(){throw Error('fixture failure')}";
        let evaluator = catalog::save(
            &store,
            project,
            &json!({
                "name":"Throws","definition":{"type":"CODE","sourceCodeLanguage":"TYPESCRIPT",
                    "sourceCode":source,"sourceJavaScript":source}
            }),
            false,
        )?;
        let rule = rules::change(
            &store,
            project,
            "create",
            &json!({
                "name":"Live", "enabled":true, "sampling":1, "filter":[],
                "evaluatorAssignments":[{"evaluatorId":evaluator}]
            }),
        )?;
        evaluate_sample(
            &store,
            project,
            Job::Live(&rule),
            &json!({"traceId":"trace","id":"span"}),
        )
        .await?;
        let query = rule_query(&rule["id"]);
        let events = event_rows(&store, project, &query)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["level"], "ERROR");
        assert_eq!(events[0]["evaluatorId"], evaluator);
        assert_eq!(events[0]["evaluationRuleId"], rule["id"]);
        assert_eq!(
            trace_rows(&store, project, &query)?[0]["id"],
            events[0]["traceId"]
        );
        assert!(event_rows(&store, project, &rule_query(&json!("other")))?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn preview_then_backfill_excludes_internal_traces_and_writes_only_once() -> Result<()> {
        use crate::evaluation::{catalog, rules, runs};
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let now = now_ns();
        let trace = "source";
        let span = "span";
        store.ingest(
            project,
            &[Record {
                trace: Trace {
                    id: trace.into(),
                    name: "Source".into(),
                    source: "SDK".into(),
                    received_ns: now,
                    start_ns: now,
                    ..Default::default()
                },
                observation: Some(Observation {
                    id: span.into(),
                    trace_id: trace.into(),
                    name: "Selected".into(),
                    kind: "GENERATION".into(),
                    start_ns: now,
                    output: json!("test"),
                    ..Default::default()
                }),
                root: true,
            }],
        )?;
        let source = "function evaluate(ctx) {return {scores:[{name:'Length',value:ctx.observation.output.length}]}}";
        let definition = json!({"type":"CODE","sourceCodeLanguage":"TYPESCRIPT","sourceCode":source,"sourceJavaScript":source});
        let evaluator = catalog::save(
            &store,
            project,
            &json!({"definition":definition,"name":"Length"}),
            false,
        )?;
        let result=runs::test(&store,project,&json!({"definition":definition,"evaluatorId":evaluator,"traceId":trace,"observationId":span})).await?;
        assert_eq!(result["success"], true);
        assert_eq!(result["scores"][0]["value"], 4);
        assert!(result.get("_pluginEpoch").is_none());
        assert!(result["executionTraceId"].is_string());
        assert_eq!(store.scores(project, None, None, 10, 0)?.1, 0);
        let job = rules::queue_batch(
            &store,
            project,
            &json!({"evalVersion":"v2","evaluatorIds":[evaluator],"query":{}}),
        )?;
        let job_id = required(&job, "id")?;
        let job = store.resource(project, BACKFILLS, job_id)?.unwrap();
        assert_eq!(job["targets"], json!([{"traceId":trace,"id":span}]));
        let original = catalog::get(&store, project, &evaluator)?;
        let pinned = &original["latestVersion"]["id"];
        assert_eq!(job["assignments"][0]["evaluatorVersionId"], *pinned);
        let replacement = source.replace("ctx.observation.output.length", "99");
        catalog::save(
            &store,
            project,
            &json!({
                "name":"Replacement", "evaluatorId":evaluator,
                "definition":{"type":"CODE", "sourceCodeLanguage":"TYPESCRIPT",
                    "sourceCode":replacement, "sourceJavaScript":replacement}
            }),
            true,
        )?;
        process_batch(&store, project, &job).await?;
        process_batch(&store, project, &job).await?;
        let (scores, count) = store.scores(project, Some(trace), None, 10, 0)?;
        assert_eq!(count, 1);
        assert_eq!(scores[0]["value"], 4);
        assert_eq!(scores[0]["metadata"]["evaluatorVersionId"], *pinned);
        assert_eq!(store.resources(project, "evaluation-runs")?.len(), 2);
        let done = store.resource(project, BACKFILLS, job_id)?.unwrap();
        assert_eq!(done["status"], "COMPLETED");
        assert_eq!(done["processed"], 1);

        // Pre-existing unpinned jobs retain the previous latest-version behavior.
        let mut legacy = job.clone();
        legacy["id"] = json!("legacy");
        legacy["assignments"] = json!([{"evaluatorId":evaluator}]);
        process_batch(&store, project, &legacy).await?;
        let (scores, count) = store.scores(project, Some(trace), None, 10, 0)?;
        assert_eq!(count, 2);
        assert!(scores.iter().any(|score| score["value"] == 99));

        // A missing pinned version must never run a different definition.
        let mut missing = job.clone();
        missing["id"] = json!("missing");
        missing["assignments"][0]["evaluatorVersionId"] = json!("gone");
        process_batch(&store, project, &missing).await?;
        assert_eq!(store.scores(project, Some(trace), None, 10, 0)?.1, 2);
        assert!(
            store
                .resources(project, "evaluation-runs")?
                .iter()
                .any(|run| run["ruleId"] == "missing"
                    && run["status"] == "FAILED"
                    && run["evaluatorVersionId"] == "gone")
        );
        Ok(())
    }

    #[tokio::test]
    async fn disabling_a_rule_in_flight_rejects_its_scores_and_remaining_spans() -> Result<()> {
        use crate::evaluation::{catalog, registry, rules};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let endpoint = format!("http://{}/v1", listener.local_addr()?);
        store.configure_provider(
            project,
            json!({
                "name":"fixture", "format":"openai", "baseUrl":endpoint, "model":"fixture"
            }),
        )?;
        let evaluator = catalog::save(
            &store,
            project,
            &json!({
                "name":"Quality", "definition":{"type":"LLM_AS_JUDGE",
                    "modelConfig":{"provider":"fixture","model":"fixture"},
                    "promptMessages":[{"role":"user","content":"Score this"}],
                    "outputDefinition":{"dataType":"NUMERIC"}}
            }),
            false,
        )?;
        let rule = rules::change(
            &store,
            project,
            "create",
            &json!({
                "name":"Live", "enabled":true, "sampling":1, "filter":[],
                "evaluatorAssignments":[{"evaluatorId":evaluator}]
            }),
        )?;
        let id = required(&rule, "id")?;
        let calls = Arc::new(AtomicUsize::new(0));
        let request_count = calls.clone();
        let db = store.clone();
        let disable = json!({"ruleId":id,"enabled":false});
        let app = Router::new().route("/v1/chat/completions", post(move || {
            request_count.fetch_add(1, Ordering::SeqCst);
            rules::change(&db, project, "setEnabled", &disable).unwrap();
            async { Json(json!({"choices":[{"message":{"content":r#"{"score":1,"scoreExplanation":"OK"}"#}}]})) }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let now = now_ns();
        let trace = Trace {
            id: "source".into(),
            name: "Source".into(),
            source: "SDK".into(),
            received_ns: now,
            start_ns: now,
            ..Default::default()
        };
        let records = ["first", "second"].map(|span| Record {
            trace: trace.clone(),
            root: span == "first",
            observation: Some(Observation {
                id: span.into(),
                trace_id: trace.id.clone(),
                name: span.into(),
                kind: "GENERATION".into(),
                start_ns: now,
                ..Default::default()
            }),
        });
        store.ingest(project, &records)?;
        let error = evaluate_trace(&store, project, &rule, &trace)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disabled"));
        assert_eq!(store.scores(project, Some(&trace.id), None, 10, 0)?.1, 0);
        let runs = store.resources(project, "evaluation-runs")?;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["status"], "FAILED");
        assert!(runs[0]["error"].as_str().unwrap().contains("disabled"));
        let events = crate::observability::projections::event_rows(
            &store,
            project,
            &rule_query(&rule["id"]),
        )?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["traceId"], runs[0]["executionTraceId"]);
        assert_eq!(events[0]["level"], "ERROR");
        assert_eq!(events[0]["statusMessage"], runs[0]["error"]);
        assert_eq!(
            store.observation(project, "first")?.unwrap().status_message,
            None
        );

        // Simulate revocation while waiting for provider credentials after claim.
        let saved = catalog::get(&store, project, &evaluator)?;
        let failure = registry::evaluate(
            &store,
            project,
            Some(&evaluator),
            &saved["definition"],
            &Value::Null,
            &Value::Null,
            Some(Job::Live(&rule)),
        )
        .await?;
        assert_eq!(failure["success"], false);
        assert!(failure["error"].as_str().unwrap().contains("disabled"));
        let events = crate::observability::projections::event_rows(
            &store,
            project,
            &rule_query(&rule["id"]),
        )?;
        assert!(
            events
                .iter()
                .any(|event| event["traceId"] == failure["executionTraceId"]
                    && event["level"] == "ERROR")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();

        let enabled = rules::change(
            &store,
            project,
            "setEnabled",
            &json!({"ruleId":id,"enabled":true}),
        )?;
        let mut stale = rule.clone();
        stale["updatedAt"] = enabled["updatedAt"].clone();
        assert!(
            store
                .access(|db| Job::Live(&stale).ensure_current(db, project))
                .is_err()
        );
        store.access(|db| Job::Live(&enabled).ensure_current(db, project))?;
        Ok(())
    }

    #[tokio::test]
    async fn upstream_judge_versions_and_live_scores_are_project_scoped_and_retry_safe() {
        let store = Store::memory().unwrap();
        let project = DEFAULT_PROJECT;
        let other = store.create_project("Other").unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route("/v1/chat/completions", post(|Json(body): Json<Value>| async move {
                assert_eq!(body["messages"][0]["role"], "system");
                assert_eq!(body["messages"][1]["content"], "Judge fixture");
                Json(json!({"choices":[{"message":{"content":"{\"score\":0.75,\"scoreExplanation\":\"Matched\"}"}}],
                "usage":{"prompt_tokens":7,"completion_tokens":4,"total_tokens":11}}))
            }));
            axum::serve(listener, app).await.unwrap();
        });
        store
            .configure_provider(
                project,
                json!({"name":"fixture","format":"openai",
            "baseUrl":endpoint,"model":"fixture"}),
            )
            .unwrap();
        let mut input = json!({"projectId":project,"evaluatorId":Uuid::new_v4().to_string(),
            "name":"Quality","definition":{"type":"LLM_AS_JUDGE",
                "modelConfig":{"provider":"fixture","model":"gpt-4o-mini"},
                "promptMessages":[{"role":"system","content":"Score the answer."},{"role":"user","content":"Judge {{output}}"}],
                "variableMapping":[{"templateVariable":"output","selectedColumnId":"output","jsonSelector":"$.text"}],
                "outputDefinition":{"dataType":"NUMERIC","reasoning":{"description":""},"score":{"minValue":0,"maxValue":1}}}});
        let rpc = |procedure, input: Value| {
            let db = &store;
            async move {
                langfuse::request(db, &json!({"procedure":procedure,"input":input}))
                    .await
                    .unwrap()
            }
        };
        let first = rpc("evalsV2.create", input.clone()).await;
        let evaluator = first["data"]["id"].as_str().unwrap();
        let retried = rpc("evalsV2.create", input.clone()).await;
        assert_eq!(retried["data"]["versions"][0]["version"], 1);
        input["definition"]["promptMessages"][0]["content"] = json!("Score the answer carefully.");
        let amended = rpc("evalsV2.update", input.clone()).await;
        assert_eq!(amended["data"]["versions"][0]["version"], 2);
        let page = rpc(
            "evalsV2.versions",
            json!({"projectId":project,"evaluatorId":evaluator,"limit":1}),
        )
        .await;
        let older = rpc("evalsV2.versions",json!({"projectId":project,"evaluatorId":evaluator,"cursor":page["data"]["nextCursor"]})).await;
        assert_eq!(older["data"]["data"][0]["version"], 1);
        let hidden = rpc(
            "evalsV2.get",
            json!({"projectId":other.id,"evaluatorId":evaluator}),
        )
        .await;
        assert_eq!(hidden["error"]["code"], "NOT_FOUND");
        let rule = rpc("evalsV2.rules.create",json!({"projectId":project,"name":"Fixture rule","targetObject":"event",
            "enabled":true,"filter":[{"column":"name","type":"string","operator":"=","value":"fixture match"}],
            "sampling":1,"evaluatorAssignments":[{"evaluatorId":evaluator,"variableMapping":null}]})).await;
        let rule = &rule["data"];
        assert_eq!(rule["enabled"], true);
        let now = now_ns();
        store
            .ingest(
                project,
                &[Record {
                    trace: Trace {
                        id: "fixture-trace".into(),
                        name: "QA fixture".into(),
                        source: "SDK".into(),
                        received_ns: now,
                        start_ns: now,
                        ..Trace::default()
                    },
                    observation: Some(Observation {
                        id: "fixture-span".into(),
                        trace_id: "fixture-trace".into(),
                        kind: "GENERATION".into(),
                        name: "fixture match".into(),
                        start_ns: now,
                        output: json!({"text":"fixture"}),
                        ..Observation::default()
                    }),
                    root: true,
                }],
            )
            .unwrap();
        poll(&store, project, rule, now + 1).await.unwrap();
        poll(&store, project, rule, now + 1).await.unwrap();
        let (scores, count) = store
            .scores(project, Some("fixture-trace"), None, 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(scores[0]["value"], 0.75);
        assert_eq!(scores[0]["observationId"], "fixture-span");
        let executions = rpc("events.all", rule_query(&rule["id"])).await;
        let results = executions["data"]["observations"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0]["traceId"],
            scores[0]["metadata"]["executionTraceId"]
        );
        assert_eq!(store.scores(&other.id, None, None, 10, 0).unwrap().1, 0);
        let summary = rpc(
            "evalsV2.executionSummaries",
            json!({"projectId":project,"evaluatorIds":[evaluator]}),
        )
        .await;
        assert_eq!(summary["data"][evaluator], json!({"total":1,"failed":0}));
        let quote = || {
            rpc(
                "evalsV2.activationCostEstimates",
                json!({
                    "projectId":project, "evaluatorIds":[evaluator], "sampling":1, "knownTestRunCostUsd":0
                }),
            )
        };
        // A live call and an unverified client hint are not test runs.
        assert!(quote().await["data"][0]["testRunCostUsd"].is_null());
        let preview = rpc("evalsV2.test", json!({"projectId":project,"evaluatorId":evaluator,
            "definition":input["definition"], "traceId":"fixture-trace","observationId":"fixture-span"
        })).await;
        let cost = &preview["data"]["estimatedCostUsd"];
        assert!(cost.as_f64().is_some_and(|c| c > 0.), "{preview}");
        assert!(preview["data"].get("_judgeDigest").is_none());
        assert_eq!(quote().await["data"][0]["testRunCostUsd"], *cost);
        input["definition"]["promptMessages"][0]["content"] = json!("New rubric");
        let changed = rpc("evalsV2.update", input).await;
        assert_eq!(changed["data"]["versions"][0]["version"], 3);
        assert!(quote().await["data"][0]["testRunCostUsd"].is_null());
        server.abort();
    }
}
