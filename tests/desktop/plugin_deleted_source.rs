use super::Desktop;
use anyhow::{Context, Result};
use axum::{Json, Router, routing::post};
use confuse::{
    model::now_ns,
    plugins,
    providers::{Completion, record_completion},
    store::{DEFAULT_PROJECT as PROJECT, Store},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tempfile::tempdir;
use tokio::{
    net::TcpListener,
    sync::Notify,
    time::{Instant, sleep, timeout},
};

fn rpc(app: &mut Desktop, procedure: &str, mut input: Value) -> Value {
    input["projectId"] = json!(PROJECT);
    let response = app.request(
        "langfuse.request",
        json!({"procedure":procedure,"input":input}),
    );
    assert!(
        response["error"].is_null(),
        "{procedure} failed: {response}"
    );
    response["data"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_a_trace_during_model_backfill_fails_the_run_and_its_execution() -> Result<()> {
    let root = tempdir()?;
    let package = root.path().join("review.confuse-plugin");
    plugins::cli(&[
        "pack".into(),
        "examples/plugins/semantic-review".into(),
        package.to_str().unwrap().into(),
    ])?;
    let store = Store::open(root.path().join("confuse.sqlite"))?;
    let source = record_completion(
        &store,
        PROJECT,
        Completion {
            source: "SDK",
            name: "Answer".into(),
            input: json!("Question"),
            output: json!("Answer"),
            start: now_ns(),
            ..Default::default()
        },
    )?;

    // Hold a real, successful model response until the source deletion commits.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1/", listener.local_addr()?);
    let router = Router::new().route(
        "/v1/chat/completions",
        post({
            let entered = entered.clone();
            let release = release.clone();
            move |Json(_body): Json<Value>| async move {
                entered.notify_one();
                release.notified().await;
                Json(json!({
                    "choices":[{"message":{"content":r#"{"score":0.8,"reasoning":"Good"}"#}}],
                    "usage":{"prompt_tokens":7,"completion_tokens":4,"total_tokens":11}
                }))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    store.configure_provider(
        PROJECT,
        json!({
            "id":"review-model","name":"Fixture","baseUrl":url,
            "format":"openai","model":"gpt-4o-mini"
        }),
    )?;
    let mut app = Desktop::launch(root.path());
    let installed = app.request("plugins.install", json!({"project":PROJECT,"path":package}));
    let binding = json!({
        "id":installed["id"], "version":installed["version"],
        "digest":installed["digest"], "evaluatorId":"review"
    });
    let plugins = app.request("plugins.list", json!({"project":PROJECT}));
    let mut grant = binding.clone();
    grant["project"] = json!(PROJECT);
    grant["connectionId"] = json!("review-model");
    grant["fingerprint"] = plugins["connections"][0]["fingerprint"].clone();
    app.request("plugins.enable", grant.clone());
    app.request("plugins.authorize", grant);
    let evaluator = rpc(
        &mut app,
        "evalsV2.create",
        json!({
            "name":"Review","definition":{"type":"PLUGIN","plugin":binding,"config":{}}
        }),
    );
    rpc(
        &mut app,
        "batchAction.runEvaluation.create",
        json!({
            "evalVersion":"v2","evaluatorIds":[evaluator["id"]],
            "query":{"traceId":source},"sourceTable":"events"
        }),
    );

    timeout(Duration::from_secs(15), entered.notified())
        .await
        .context("model request never arrived")?;
    let pending = store.resources(PROJECT, "evaluation-runs")?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["status"], "RUNNING");
    assert_eq!(pending[0]["targetTraceId"], source);
    assert_eq!(
        app.request("traces.delete", json!({"project":PROJECT,"id":source})),
        true
    );
    assert!(store.trace(PROJECT, &source)?.is_none());
    release.notify_one();

    let run_id = pending[0]["id"].as_str().context("missing run ID")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let run = loop {
        let row = store
            .resource(PROJECT, "evaluation-runs", run_id)?
            .context("run disappeared")?;
        if row["status"] != "RUNNING" {
            break row;
        }
        assert!(Instant::now() < deadline, "model run never finished: {row}");
        sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(store.scores(PROJECT, None, None, 10, 0)?.1, 0);
    assert_eq!(run["status"], "FAILED", "{run}");
    assert_eq!(run["success"], false);
    assert_eq!(
        run["error"],
        "Evaluation target trace or observation no longer exists"
    );
    let execution = run["executionTraceId"]
        .as_str()
        .context("missing execution trace")?;
    let (observations, count) = store.observations(PROJECT, Some(execution), None, 10, 0)?;
    assert_eq!(count, 1);
    let observation = &observations[0];
    assert_eq!(observation.level, "ERROR");
    assert_eq!(observation.status_message.as_deref(), run["error"].as_str());
    assert_eq!(observation.usage["total"], 11);
    app.quit();
    server.abort();
    Ok(())
}
