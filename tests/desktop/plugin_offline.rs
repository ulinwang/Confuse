use super::Desktop;
use confuse::{
    model::{Observation, Record, Trace, now_ns},
    store::{DEFAULT_PROJECT as PROJECT, Store},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

fn sample(store: &Store, project: &str, trace: &str, output: &str) {
    let now = now_ns();
    store
        .ingest(
            project,
            &[Record {
                trace: Trace {
                    id: trace.into(),
                    name: "Conversation".into(),
                    source: "SDK".into(),
                    received_ns: now,
                    start_ns: now,
                    ..Default::default()
                },
                observation: Some(Observation {
                    id: format!("{trace}-span"),
                    trace_id: trace.into(),
                    kind: "GENERATION".into(),
                    name: "Answer".into(),
                    start_ns: now,
                    input: json!("Question"),
                    output: json!(output),
                    ..Default::default()
                }),
                root: true,
            }],
        )
        .unwrap();
}

fn rpc(app: &mut Desktop, procedure: &str, mut input: Value) -> Value {
    input["projectId"] = json!(PROJECT);
    let reply = app.request(
        "langfuse.request",
        json!({"procedure":procedure,"input":input}),
    );
    assert!(reply["error"].is_null(), "{procedure} failed: {reply}");
    reply["data"].clone()
}

fn install(app: &mut Desktop, file: &Path) -> Value {
    let package = app.request("plugins.install", json!({"project":PROJECT,"path":file}));
    let identity = json!({"project":PROJECT,"id":package["id"],"version":package["version"],"digest":package["digest"]});
    app.request("plugins.enable", identity.clone());
    identity
}

fn definition(identity: &Value, evaluator: &str) -> Value {
    let mut binding = identity.clone();
    binding.as_object_mut().unwrap().remove("project");
    binding["evaluatorId"] = json!(evaluator);
    json!({"type":"PLUGIN","plugin":binding,"config":{}})
}

fn preview(app: &mut Desktop, owner: &Value) -> Value {
    rpc(
        app,
        "evalsV2.test",
        json!({
            "evaluatorId":owner["id"],"definition":owner["definition"],
            "traceId":"history","observationId":"history-span"
        }),
    )
}

fn backfill(app: &mut Desktop, ids: Value) -> Value {
    let job = rpc(
        app,
        "batchAction.runEvaluation.create",
        json!({
            "evalVersion":"v2","evaluatorIds":ids,"query":{"traceId":"history"},"sourceTable":"events"
        }),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let row = rpc(app, "batchAction.byId", json!({"batchActionId":job["id"]}));
        if !matches!(row["status"].as_str(), Some("QUEUED" | "PROCESSING")) {
            assert_eq!(row["processedCount"], 1);
            return row;
        }
        assert!(Instant::now() < deadline, "backfill did not finish: {row}");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn packed_offline_evaluator_pins_versions_and_runs_on_backfill_and_new_observations() {
    let root = tempdir().unwrap();
    let file = root.path().join("match.confuse-plugin");
    let output = Command::new(env!("CARGO_BIN_EXE_confuse"))
        .args(["plugin", "pack", "examples/plugins/exact-match"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let store = Store::open(root.path().join("confuse.sqlite")).unwrap();
    let other = store.create_project("Other").unwrap();
    sample(&store, PROJECT, "history", "ok");
    sample(&store, &other.id, "history", "foreign");
    let mut app = Desktop::launch(root.path());
    let original = install(&mut app, &file);
    let draft = definition(&original, "match");
    // The create page keeps its draft ID when switching from an offline
    // contribution to an LLM judge. The free preview must not price the judge.
    let draft_id = uuid::Uuid::new_v4().to_string();
    let trial = preview(&mut app, &json!({"id":draft_id, "definition":draft}));
    assert_eq!(trial["estimatedCostUsd"], 0.0);
    let judge = rpc(
        &mut app,
        "evalsV2.create",
        json!({"name":"Quality","evaluatorId":draft_id,
        "definition":{"type":"LLM_AS_JUDGE","promptMessages":[{"role":"user","content":"Check the answer."}],
        "outputDefinition":{"dataType":"NUMERIC"}}}),
    );
    assert_eq!(judge["usesModel"], true);
    let quote = rpc(
        &mut app,
        "evalsV2.activationCostEstimates",
        json!({"evaluatorIds":[draft_id],"sampling":1,"knownTestRunCostUsd":0}),
    );
    assert_eq!(quote[0]["matchingObservations"], 1);
    assert!(quote[0]["testRunCostUsd"].is_null());
    assert!(quote[0]["estimatedCostUsd"].is_null());

    let first = rpc(
        &mut app,
        "evalsV2.create",
        json!({"name":"Match","definition":draft}),
    );
    assert_eq!(first["usesModel"], false);
    assert_eq!(first["definition"]["config"]["expected"], "OK");
    let initial = preview(&mut app, &first);
    assert_eq!(initial["scores"][0]["value"], 0);
    assert_eq!(initial["estimatedCostUsd"], 0.0);
    assert!(initial["executionTraceId"].is_string());
    assert!(initial.get("_pluginEpoch").is_none());
    assert_eq!(store.scores(PROJECT, None, None, 10, 0).unwrap().1, 0);

    let id = &first["id"];
    let mut changed = draft.clone();
    changed["config"]["ignoreCase"] = json!(true);
    let updated = rpc(
        &mut app,
        "evalsV2.update",
        json!({"name":"Match","definition":changed,"evaluatorId":id}),
    );
    assert_eq!(updated["latestVersion"]["version"], 2);
    assert_eq!(preview(&mut app, &updated)["scores"][0]["value"], 1);
    let history = rpc(&mut app, "evalsV2.versions", json!({"evaluatorId":id}));
    assert_eq!(history["data"][1]["config"]["ignoreCase"], false);
    assert_eq!(history["data"][0]["plugin"], draft["plugin"]);
    assert!(!history.to_string().contains("function evaluate"));
    let unauthorized = app.request(
        "langfuse.request",
        json!({"procedure":"evalsV2.create",
        "input":{"projectId":other.id,"name":"Foreign","definition":changed}}),
    );
    assert!(unauthorized["error"].is_object());

    // A coinstalled newer version must never take over an older binding.
    let next_file = root.path().join("next.confuse-plugin");
    let mut next: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    next["manifest"]["version"] = json!("2.0.0");
    next["scripts"]["match"] = json!("function evaluate(){throw Error('fixture failure')}");
    fs::write(&next_file, serde_json::to_vec(&next).unwrap()).unwrap();
    let alternate = install(&mut app, &next_file);
    assert_eq!(preview(&mut app, &updated)["scores"][0]["value"], 1);
    app.request("plugins.disable", original.clone());
    let blocked = rpc(&mut app, "evalsV2.get", json!({"evaluatorId":id}));
    assert_eq!(blocked["status"], "BLOCKED");
    assert_eq!(blocked["blockReason"], "PLUGIN_UNAVAILABLE");
    let blocked_job = app.request(
        "langfuse.request",
        json!({"procedure":"batchAction.runEvaluation.create",
        "input":{"projectId":PROJECT,"evalVersion":"v2","evaluatorIds":[id],"query":{}}}),
    );
    assert!(blocked_job["error"].is_object());
    app.request("plugins.uninstall", original.clone());
    let still_blocked = rpc(&mut app, "evalsV2.get", json!({"evaluatorId":id}));
    assert_eq!(still_blocked["status"], "BLOCKED");
    assert_eq!(still_blocked["latestVersion"]["plugin"], draft["plugin"]);
    assert_eq!(install(&mut app, &file), original);
    app.quit();

    let mut app = Desktop::launch(root.path());
    let restored = rpc(&mut app, "evalsV2.get", json!({"evaluatorId":id}));
    assert_eq!(restored["status"], "INACTIVE");
    assert_eq!(
        restored["latestVersion"]["id"],
        updated["latestVersion"]["id"]
    );
    let failing = rpc(
        &mut app,
        "evalsV2.create",
        json!({"name":"Failure","definition":definition(&alternate,"match")}),
    );
    let rule = rpc(
        &mut app,
        "evalsV2.rules.create",
        json!({
            "name":"New observations","targetObject":"event","enabled":true,"filter":[],"sampling":1,
            "evaluatorAssignments":[{"evaluatorId":failing["id"]},{"evaluatorId":id}]
        }),
    );
    // This SDK observation only matches the experiment reference, not the configured default.
    sample(&store, PROJECT, "live", "Different");
    store
        .put_resource(
            PROJECT,
            "experiments",
            json!({"id":"trial","status":"Complete","datasetId":"set"}),
        )
        .unwrap();
    store
        .put_resource(
            PROJECT,
            "experiment-items",
            json!({
                "id":"row-1","experimentId":"trial","traceId":"live","observationId":"live-span",
                "datasetItemId":"test","expectedOutput":"Different","datasetItemMetadata":{}
            }),
        )
        .unwrap();
    let batch = backfill(&mut app, json!([id]));
    assert_eq!(batch["status"], "COMPLETED");
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if store.scores(PROJECT, Some("live"), None, 10, 0).unwrap().1 > 0 {
            break;
        }
        assert!(Instant::now() < until, "live rule never produced a score");
        thread::sleep(Duration::from_millis(100));
    }
    for (trace, job) in [("history", &batch["id"]), ("live", &rule["id"])] {
        let (rows, total) = store.scores(PROJECT, Some(trace), None, 10, 0).unwrap();
        assert_eq!(total, 1);
        let score = &rows[0];
        assert_eq!(score["source"], "EVAL");
        assert_eq!(score["observationId"], format!("{trace}-span"));
        assert_eq!(score["metadata"]["evaluationRuleId"], *job);
        assert_eq!(
            score["metadata"]["evaluatorVersionId"],
            updated["latestVersion"]["id"]
        );
        assert_eq!(score["metadata"]["plugin"], draft["plugin"]);
        assert_eq!(score["value"], 1);
        let execution = score["metadata"]["executionTraceId"].as_str().unwrap();
        let recorded = store.trace(PROJECT, execution).unwrap().unwrap();
        assert_eq!(recorded.source, "Evaluator");
        assert_eq!(recorded.environment, "confuse-plugin-eval");
        if trace == "history" {
            assert_eq!(recorded.metadata["evaluationBackfillId"], *job);
            assert!(recorded.metadata.get("evaluationRuleId").is_none());
        } else {
            assert_eq!(recorded.metadata["evaluationRuleId"], *job);
        }
    }
    let query = |id: &Value| {
        json!({"filter":[
            {"column":"ruleId","type":"stringOptions","operator":"any of","value":[id]},
            {"column":"environment","type":"stringOptions","operator":"any of",
                "value":["langfuse-code-eval","langfuse-llm-as-a-judge","confuse-plugin-eval"]},
            {"column":"isRootObservation","type":"boolean","operator":"=","value":true}
        ]})
    };
    let events = rpc(&mut app, "events.all", query(&rule["id"]));
    let rows = events["observations"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["ruleId"] == rule["id"]));
    assert!(
        rows.iter()
            .any(|row| row["evaluatorId"] == *id && row["level"] == "DEFAULT")
    );
    assert!(
        rows.iter()
            .any(|row| row["evaluatorId"] == failing["id"] && row["level"] == "ERROR")
    );
    let traces = rpc(&mut app, "traces.all", query(&rule["id"]));
    assert_eq!(traces["traces"].as_array().unwrap().len(), 2);
    for excluded in [&batch["id"], &json!("test")] {
        assert_eq!(
            rpc(&mut app, "events.countAll", query(excluded))["totalCount"],
            0
        );
    }
    assert_eq!(store.scores(PROJECT, None, None, 10, 0).unwrap().1, 2);
    assert_eq!(store.scores(&other.id, None, None, 10, 0).unwrap().1, 0);
    app.quit();
}

#[test]
fn failed_offline_contributions_cannot_prevent_other_scores_or_access_host_bindings() {
    let root = tempdir().unwrap();
    let store = Store::open(root.path().join("confuse.sqlite")).unwrap();
    sample(&store, PROJECT, "history", "ok");
    let file = root.path().join("limits.confuse-plugin");
    let scripts = json!({
        "timeout":"function evaluate(){while(true){}}",
        "invalid":"function evaluate(){return {scores:[{name:'ok',value:1},{name:'bad',value:{}}]}}",
        "oversized":"function evaluate(){return {scores:[{name:'large',value:'x'.repeat(150000)}]}}",
        "empty":"function evaluate(){return {scores:[]}}",
        "many":r#"async function evaluate(ctx) {
            if (typeof fetch !== 'undefined' || typeof process !== 'undefined' ||
                typeof require !== 'undefined' || typeof std !== 'undefined' ||
                typeof Deno !== 'undefined' || typeof XMLHttpRequest !== 'undefined' ||
                ctx.projectId || ctx.connection || ctx.apiKey || globalThis.previous) throw Error('not isolated');
            globalThis.previous = true;
            return { scores:[
                {name:'Length',value:await Promise.resolve(ctx.observation.output.length)},
                {name:'Category',value:'ok',metadata:{evaluatorId:'invalid'},configId:'foreign'}
            ]};
        }"#
    });
    let items = scripts
        .as_object()
        .unwrap()
        .keys()
        .map(|name| json!({"id":name,"name":name,"mode":"offline"}))
        .collect::<Vec<_>>();
    let package = json!({"manifest":{"id":"fixtures.limits","name":"Limits","publisher":"Tests",
        "apiVersion":1,"version":"1.0.0","contributes":{"evaluators":items}},"scripts":scripts});
    fs::write(&file, serde_json::to_vec(&package).unwrap()).unwrap();
    let mut app = Desktop::launch(root.path());
    let identity = install(&mut app, &file);
    let mut ids = vec![];
    for item in ["timeout", "invalid", "oversized", "empty", "many"] {
        let draft = definition(&identity, item);
        let owner = rpc(
            &mut app,
            "evalsV2.create",
            json!({"definition":draft,"name":item}),
        );
        let outcome = preview(&mut app, &owner);
        match item {
            "empty" => assert_eq!(outcome["scores"], json!([])),
            "many" => assert_eq!(outcome["scores"][0]["value"], 2),
            _ => {
                assert_eq!(outcome["success"], false);
                assert_eq!(outcome["error"]["code"], "PLUGIN_FAILURE");
                assert!(outcome["executionTraceId"].is_string());
                assert!(outcome.get("scores").is_none());
            }
        }
        ids.push(owner["id"].clone());
    }
    assert_eq!(store.scores(PROJECT, None, None, 10, 0).unwrap().1, 0);
    let batch = backfill(&mut app, json!(ids));
    assert_eq!(batch["failedCount"], 1);
    let (scores, count) = store.scores(PROJECT, None, None, 10, 0).unwrap();
    assert_eq!(count, 2);
    assert!(
        scores
            .iter()
            .all(|score| score["metadata"]["evaluatorId"] == ids[4] && score["configId"].is_null())
    );
    let runs = store.resources(PROJECT, "evaluation-runs").unwrap();
    let background = runs
        .iter()
        .filter(|row| row["ruleId"] == batch["id"])
        .collect::<Vec<_>>();
    assert_eq!(background.len(), 5);
    assert_eq!(
        background
            .iter()
            .filter(|row| row["success"] == true)
            .count(),
        2
    );
    assert!(
        background
            .iter()
            .all(|row| row.get("_pluginEpoch").is_none())
    );
    app.quit();
}
