use super::Desktop;
use anyhow::{Context, Result};
use axum::{Json, Router, routing::post};
use confuse::{
    model::{Record, now_ns},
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

#[derive(Clone, Copy)]
enum Failure {
    Deleted,
    Replaced,
    Updated,
    EndpointChangedBack,
    Truncated,
    Empty,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_a_trace_during_model_backfill_fails_the_run_and_its_execution() -> Result<()> {
    failed_backfill(Failure::Deleted).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recreating_a_trace_with_the_same_ids_discards_the_old_score() -> Result<()> {
    failed_backfill(Failure::Replaced).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn updating_an_observation_in_place_discards_the_old_score() -> Result<()> {
    failed_backfill(Failure::Updated).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restoring_the_original_endpoint_does_not_authorize_a_pending_score() -> Result<()> {
    failed_backfill(Failure::EndpointChangedBack).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn truncated_model_response_retains_billed_usage() -> Result<()> {
    failed_backfill(Failure::Truncated).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_model_response_retains_billed_usage() -> Result<()> {
    failed_backfill(Failure::Empty).await
}

async fn failed_backfill(failure: Failure) -> Result<()> {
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

    // Make the in-flight changes deterministic without relying on model latency.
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
                let content = if matches!(failure, Failure::Empty) {
                    ""
                } else {
                    r#"{"score":0.8,"reasoning":"Good"}"#
                };
                let finish = if matches!(failure, Failure::Truncated) {
                    "length"
                } else {
                    "stop"
                };
                Json(json!({
                    "choices":[{"message":{"content":content},"finish_reason":finish}],
                    "usage":{"prompt_tokens":7,"completion_tokens":4,"total_tokens":11}
                }))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let configure = |base: &str| {
        store.configure_provider(
            PROJECT,
            json!({
                "id":"review-model","name":"Fixture","baseUrl":base,
                "format":"openai","model":"gpt-4o-mini"
            }),
        )
    };
    configure(&url)?;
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
    let mut trace = store.trace(PROJECT, &source)?.unwrap();
    let mut obs = store
        .observations(PROJECT, Some(&source), None, 10, 0)?
        .0
        .remove(0);
    if matches!(failure, Failure::Deleted | Failure::Replaced) {
        assert_eq!(
            app.request("traces.delete", json!({"project":PROJECT,"id":source})),
            true
        );
        assert!(store.trace(PROJECT, &source)?.is_none());
    }
    if matches!(failure, Failure::Updated | Failure::Replaced) {
        obs.output = json!("New answer");
        trace.received_ns = now_ns();
        store.ingest(
            PROJECT,
            &[Record {
                trace,
                observation: Some(obs),
                root: true,
            }],
        )?;
    }
    if matches!(failure, Failure::EndpointChangedBack) {
        configure(&format!("{url}changed/"))?;
        configure(&url)?;
        let listing = app.request("plugins.list", json!({"project":PROJECT}));
        assert!(listing["packages"][0]["evaluators"][0]["authorization"].is_null());
    }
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
    let reason = match failure {
        Failure::Deleted => "Evaluation target trace or observation no longer exists",
        Failure::Updated | Failure::Replaced => "Evaluation target changed while evaluating",
        Failure::EndpointChangedBack => "Plugin model permission changed",
        Failure::Truncated => "Model output was truncated",
        Failure::Empty => "Fixture returned no text",
    };
    assert_eq!(
        run["error"].as_str().or(run["error"]["message"].as_str()),
        Some(reason)
    );
    let execution = run["executionTraceId"]
        .as_str()
        .context("missing execution trace")?;
    let (observations, count) = store.observations(PROJECT, Some(execution), None, 10, 0)?;
    assert_eq!(count, 1);
    let observation = &observations[0];
    assert_eq!(observation.level, "ERROR");
    assert_eq!(observation.status_message.as_deref(), Some(reason));
    // Revocation can cancel the request before the provider returns any usage.
    if !matches!(failure, Failure::EndpointChangedBack) {
        assert_eq!(observation.usage["total"], 11);
        assert!(
            run["estimatedCostUsd"]
                .as_f64()
                .is_some_and(|cost| cost > 0.0)
        );
        assert_eq!(run["estimatedCostUsd"], observation.cost["total"]);
    }
    app.quit();
    server.abort();
    Ok(())
}
