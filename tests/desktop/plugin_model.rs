use super::Desktop;
use axum::{Json, Router, routing::post};
use confuse::{
    model::{Observation, Record, Trace, now_ns, stable_id},
    store::{DEFAULT_PROJECT, Store},
};
use serde_json::{Value, json};
use std::{
    io::Write,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn send(app: &mut Desktop, channel: &str, payload: &Value) -> u64 {
    app.id += 1;
    writeln!(
        app.input,
        "{}",
        json!({"id":app.id,"channel":channel,"payload":payload})
    )
    .unwrap();
    app.input.flush().unwrap();
    app.id
}

const ALTERNATE_RUBRIC: &str = "Check every citation in the response.";

fn check_preview_costs(app: &mut Desktop, store: &Store, definition: &Value) {
    let project = DEFAULT_PROJECT;
    let evaluator = uuid::Uuid::new_v4().to_string();
    let rpc = |app: &mut Desktop, procedure: &str, mut input: Value| {
        input["projectId"] = json!(project);
        input["evaluatorId"] = json!(evaluator);
        let reply = app.request(
            "langfuse.request",
            json!({"procedure":procedure,"input":input}),
        );
        assert!(reply["error"].is_null(), "{reply}");
        reply["data"].clone()
    };
    let quote = |app: &mut Desktop| {
        let estimates = rpc(
            app,
            "evalsV2.activationCostEstimates",
            json!({"evaluatorIds":[evaluator],"sampling":1,"knownTestRunCostUsd":99}),
        );
        assert_eq!(estimates[0]["matchingObservations"], 1);
        assert_eq!(
            estimates[0]["estimatedCostUsd"],
            estimates[0]["testRunCostUsd"]
        );
        estimates[0]["testRunCostUsd"].clone()
    };
    let test = |app: &mut Desktop, draft: &Value| {
        let result = rpc(
            app,
            "evalsV2.test",
            json!({
                "definition":draft,"traceId":"source","observationId":"span"
            }),
        );
        assert_eq!(result["success"], true, "{result}");
        assert!(result["estimatedCostUsd"].is_number());
        result["estimatedCostUsd"].clone()
    };

    // A preview made before creation has no version ID. Omitting the default
    // config and saving it explicitly describe the same plugin execution.
    let mut draft = definition.clone();
    draft["config"] = json!({});
    let original = test(app, &draft);
    let saved = json!({"name":"Preview costs","definition":definition});
    rpc(app, "evalsV2.create", saved.clone());
    assert_eq!(quote(app), original);
    draft["config"] = json!({"rubric":ALTERNATE_RUBRIC});
    let alternative = test(app, &draft);
    assert_ne!(alternative, original);
    assert_eq!(
        quote(app),
        original,
        "a different draft must not override the saved quote"
    );
    let mut changed = saved.clone();
    changed["definition"]["config"] = json!({"rubric":"Untested rubric"});
    rpc(app, "evalsV2.update", changed);
    assert!(quote(app).is_null());
    rpc(app, "evalsV2.update", saved);
    assert_eq!(quote(app), original);

    // Neither automatic runs nor failed or pre-digest previews are estimates.
    let mut row = store
        .resources(project, "evaluation-runs")
        .unwrap()
        .into_iter()
        .find(|row| row["evaluatorId"] == evaluator && row["estimatedCostUsd"] == original)
        .unwrap();
    assert!(row["evaluatorVersionId"].is_null());
    assert!(row["definitionDigest"].is_string());
    assert!(row.get("config").is_none());
    for (rule, success) in [("live", true), ("test", false), ("test", true)] {
        row["ruleId"] = json!(rule);
        row["success"] = json!(success);
        if rule == "test" && success {
            store
                .delete_resource(project, "evaluation-runs", row["id"].as_str().unwrap())
                .unwrap();
            row.as_object_mut().unwrap().remove("definitionDigest");
        }
        store
            .put_resource(project, "evaluation-runs", row.clone())
            .unwrap();
        assert!(quote(app).is_null(), "{row}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_plugin_requires_a_current_project_grant_and_cancels_in_flight() {
    let data = tempdir().unwrap();
    let path = data.path().join("review.confuse-plugin");
    let pack = Command::new(env!("CARGO_BIN_EXE_confuse"))
        .args(["plugin", "pack", "examples/plugins/semantic-review"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        pack.status.success(),
        "{}",
        String::from_utf8_lossy(&pack.stderr)
    );

    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen = requests.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let seen = seen.clone();
            async move {
                let prompt_tokens = if body["messages"][0]["content"].as_str()
                    .is_some_and(|prompt| prompt.contains(ALTERNATE_RUBRIC)) { 700 } else { 7 };
                let number = {
                    let mut calls = seen.lock().unwrap();
                    calls.push(body);
                    calls.len()
                };
                if number == 2 {
                    tokio::time::sleep(Duration::from_secs(12)).await;
                }
                Json(json!({
                    "choices":[{"message":{"content":r#"{"score":0.8,"reasoning":"Good"}"#}}],
                    "usage":{"prompt_tokens":prompt_tokens,"completion_tokens":4,"total_tokens":prompt_tokens+4}
                }))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let store = Store::open(data.path().join("confuse.sqlite")).unwrap();
    let project = DEFAULT_PROJECT;
    let other = store.create_project("Other").unwrap();
    let set_connection = |model: &str| {
        store.configure_provider(project,
        json!({"id":"review-model","name":"Fixture","baseUrl":url,"format":"openai","model":model})).unwrap()
    };
    set_connection("gpt-4o-mini");
    let now = now_ns();
    store
        .ingest(
            project,
            &[Record {
                trace: Trace {
                    id: "source".into(),
                    source: "SDK".into(),
                    name: "Sample".into(),
                    start_ns: now,
                    received_ns: now,
                    ..Default::default()
                },
                observation: Some(Observation {
                    id: "span".into(),
                    trace_id: "source".into(),
                    kind: "GENERATION".into(),
                    name: "Sample".into(),
                    input: json!("Fixture input"),
                    output: json!("Fixture output"),
                    start_ns: now,
                    ..Default::default()
                }),
                root: true,
            }],
        )
        .unwrap();

    let mut app = Desktop::launch(data.path());
    let installed = app.request("plugins.install", json!({"project":project,"path":path}));
    assert_eq!(installed["id"], "example.semantic-review");
    let binding = json!({"id":installed["id"],"version":installed["version"],"digest":installed["digest"],"evaluatorId":"review"});
    let connections =
        app.request("plugins.list", json!({"project":project}))["connections"].clone();
    let grant = |project: &str| {
        let mut input = binding.clone();
        input["project"] = json!(project);
        input["connectionId"] = json!("review-model");
        input["fingerprint"] = connections[0]["fingerprint"].clone();
        input
    };
    app.request("plugins.enable", grant(project));
    app.request("plugins.enable", grant(&other.id));
    assert!(app.exchange("plugins.authorize", grant(&other.id))["error"].is_string());
    let definition = json!({"type":"PLUGIN","plugin":binding,"config":{}});
    let create = |project: &str| json!({"procedure":"evalsV2.create","input":{"projectId":project,"name":"Review","definition":definition}});
    assert!(app.request("langfuse.request", create(project))["error"].is_object());
    app.request("plugins.authorize", grant(project));
    assert!(app.request("langfuse.request", create(&other.id))["error"].is_object());
    let owner = app.request("langfuse.request", create(project))["data"].clone();
    assert_eq!(owner["usesModel"], true, "{owner}");
    let preview = json!({"procedure":"evalsV2.test","input":{"projectId":project,"evaluatorId":owner["id"],
        "definition":definition,"traceId":"source","observationId":"span"}});
    let mut incorrect = preview.clone();
    incorrect["input"]["definition"]["plugin"]["version"] = json!("9.0.0");
    assert!(app.request("langfuse.request", incorrect)["error"].is_object());
    assert!(requests.lock().unwrap().is_empty());

    let result = app.request("langfuse.request", preview.clone());
    let data = &result["data"];
    assert_eq!(data["success"], true, "{result}");
    assert!(data.get("_pluginEpoch").is_none());
    assert!(data.get("_grantGeneration").is_none());
    assert_eq!(data["scores"][0]["value"], 0.8);
    assert_eq!(data["scores"][0]["comment"], "Good");
    let trace = data["executionTraceId"].as_str().unwrap();
    let obs = store
        .observation(project, &stable_id(&[trace, "completion"], 8))
        .unwrap()
        .unwrap();
    assert_eq!(obs.usage["total"], 11);
    assert_eq!(obs.model.as_deref(), Some("gpt-4o-mini"));
    assert_eq!(obs.metadata["plugin"], binding);
    assert!(
        data["estimatedCostUsd"]
            .as_f64()
            .is_some_and(|cost| cost > 0.0)
    );
    let cost_request = json!({"procedure":"evalsV2.activationCostEstimates","input":{
        "projectId":project,"evaluatorIds":[owner["id"]],"sampling":1,"knownTestRunCostUsd":99
    }});
    let quote = |app: &mut Desktop| {
        let reply = app.request("langfuse.request", cost_request.clone());
        assert_eq!(reply["data"][0]["matchingObservations"], 1, "{reply}");
        reply
    };
    let estimate = quote(&mut app);
    assert_eq!(
        estimate["data"][0]["testRunCostUsd"],
        data["estimatedCostUsd"]
    );
    assert_eq!(
        estimate["data"][0]["estimatedCostUsd"],
        data["estimatedCostUsd"]
    );
    assert!(store.trace(&other.id, trace).unwrap().is_none());
    assert_eq!(
        store
            .scores(project, Some("source"), None, 10, 0)
            .unwrap()
            .1,
        0
    );
    {
        let calls = requests.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["model"], "gpt-4o-mini");
        assert_eq!(calls[0]["max_completion_tokens"], 2048);
        assert!(
            calls[0]["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("Fixture output")
        );
        assert!(calls[0].get("tools").is_none());
    }

    let test_id = send(&mut app, "langfuse.request", &preview);
    let until = Instant::now() + Duration::from_secs(6);
    while requests.lock().unwrap().len() < 2 {
        assert!(Instant::now() < until, "model request did not arrive");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let start = Instant::now();
    let revoke_id = send(&mut app, "plugins.revoke", &grant(project));
    let replies = [app.receive(), app.receive()];
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "revocation waited for the model"
    );
    let reply = |id| replies.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(reply(revoke_id)["result"], true);
    let cancelled = &reply(test_id)["result"]["data"];
    assert_eq!(cancelled["success"], false, "{replies:?}");
    assert!(cancelled.get("scores").is_none());
    assert!(app.request("langfuse.request", preview.clone())["error"].is_object());
    let revoked = quote(&mut app);
    assert!(revoked["data"][0]["testRunCostUsd"].is_null(), "{revoked}");
    app.request("plugins.authorize", grant(project));
    // Even an identical model and connection now have a distinct grant.
    let reauthorized = quote(&mut app);
    assert!(
        reauthorized["data"][0]["testRunCostUsd"].is_null(),
        "{reauthorized}"
    );
    assert!(reauthorized["data"][0]["estimatedCostUsd"].is_null());

    // Restoring the approved model cannot revive its grant or its preview price.
    let retested = app.request("langfuse.request", preview.clone());
    assert_eq!(retested["data"]["success"], true);
    assert!(quote(&mut app)["data"][0]["testRunCostUsd"].is_number());
    set_connection("temporary-model");
    set_connection("gpt-4o-mini");
    assert!(quote(&mut app)["data"][0]["testRunCostUsd"].is_null());
    assert!(app.request("langfuse.request", preview.clone())["error"].is_object());
    app.request("plugins.authorize", grant(project));
    assert!(quote(&mut app)["data"][0]["testRunCostUsd"].is_null());
    assert_eq!(requests.lock().unwrap().len(), 3);

    check_preview_costs(&mut app, &store, &owner["definition"]);
    set_connection("changed-model");
    assert!(app.exchange("plugins.authorize", grant(project))["error"].is_string());
    let detail = app.request(
        "langfuse.request",
        json!({"procedure":"evalsV2.get","input":{"projectId":project,"evaluatorId":owner["id"]}}),
    );
    assert_eq!(detail["data"]["status"], "BLOCKED");
    assert!(app.request("langfuse.request", preview)["error"].is_object());
    assert_eq!(requests.lock().unwrap().len(), 5);
    assert_eq!(store.scores(project, None, None, 10, 0).unwrap().1, 0);

    // A changed model requires a fresh authorization and a saved version.
    let refreshed = app.request("plugins.list", json!({"project":project}));
    let mut approval = grant(project);
    approval["fingerprint"] = refreshed["connections"][0]["fingerprint"].clone();
    app.request("plugins.authorize", approval);
    let experiment_rule = json!({"procedure":"evalsV2.rules.create","input":{
        "projectId":project, "name":"Assess experiments", "targetObject":"experiment",
        "enabled":true,"filter":[],"sampling":1,"evaluatorAssignments":[{"evaluatorId":owner["id"]}]
    }});
    assert!(app.request("langfuse.request", experiment_rule.clone())["error"].is_object());
    let saved = app.request(
        "langfuse.request",
        json!({"procedure":"evalsV2.update","input":{
            "projectId":project,"evaluatorId":owner["id"],"name":"Review","definition":definition
        }}),
    );
    let version = &saved["data"]["latestVersion"];
    assert_eq!(version["version"], 2, "{saved}");
    assert_eq!(version["model"], "changed-model");
    let rule = app.request("langfuse.request", experiment_rule);
    assert!(rule["data"]["id"].is_string(), "{rule}");

    let dataset = store
        .put_resource(project, "datasets", json!({"name":"Example"}))
        .unwrap();
    store.put_resource(project, "dataset-items",json!({
        "datasetId":dataset["id"], "input":"Trial input", "expectedOutput":"Reference output"
    })).unwrap();
    let run = app.request(
        "workspace.run-experiment",
        json!({"project":project,"data":{
            "name":"Trial", "datasetId":dataset["id"], "provider":"review-model"
        }}),
    );
    let until = Instant::now() + Duration::from_secs(28);
    let scores = loop {
        let (scores, count) = store.scores(project, None, None, 10, 0).unwrap();
        if count > 0 {
            break scores;
        }
        assert!(
            Instant::now() < until,
            "No experiment score, runs: {:?}",
            store.resources(project, "evaluation-runs")
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let items = store.resources(project, "experiment-items").unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["experimentId"], run["id"]);
    assert_eq!(scores.len(), 1);
    assert_eq!(scores[0]["traceId"], items[0]["traceId"]);
    assert_eq!(scores[0]["metadata"]["evaluatorVersionId"], version["id"]);
    assert_eq!(
        scores[0]["metadata"]["evaluationRuleId"],
        rule["data"]["id"]
    );
    assert_eq!(scores[0]["metadata"]["plugin"], binding);
    assert_eq!(scores[0]["value"], 0.8);
    {
        let calls = requests.lock().unwrap();
        // Five previews, one experiment generation and exactly one plugin request.
        assert_eq!(calls.len(), 7);
        assert_eq!(calls[6]["model"], "changed-model");
        assert!(
            calls[6]["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("Reference output")
        );
    }
    app.quit();
    server.abort();
}
