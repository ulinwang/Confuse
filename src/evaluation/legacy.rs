//! Adapter for the original trace-level, single-score workspace contract.
use crate::{
    experiments,
    model::{Trace, stable_id},
    resources::read_resource,
    shared::{required, script::with_evaluation_runtime},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use uuid::Uuid;

fn score_id(trace: &str, evaluator: &str) -> String {
    stable_id(&["evaluator", trace, evaluator], 16)
}

// Manual workspace requests may explicitly re-evaluate a trace. Automatic
// execution must instead reserve a sample before starting any model I/O.
pub(crate) async fn evaluate_trace(store: &Store, project: &str, payload: &Value) -> Result<Value> {
    let trace_id = required(payload, "traceId")?;
    let evaluator = store
        .resource(project, "evaluators", required(payload, "evaluator")?)?
        .context("Evaluator not found")?;
    let evaluator_id = required(&evaluator, "id")?;
    // A trace ID can be reused. Its automatic reservation is removed by
    // cascade on deletion, even if an identical trace is later re-ingested.
    let target = |db: &Connection| -> Result<_> {
        let (raw, token): (String, Option<String>) = db
            .query_row(
                "SELECT t.data,c.token FROM traces t LEFT JOIN legacy_evaluation_claims c
                 ON c.project=t.project AND c.trace=t.id AND c.evaluator=?3
                 WHERE t.project=?1 AND t.id=?2",
                params![project, trace_id, evaluator_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .context("Trace not found")?;
        let trace: Trace = decode(&raw)?;
        let item = if trace.source == "Experiment" {
            experiments::evaluation_item(db, project, trace_id, evaluator_id)?
        } else {
            None
        };
        Ok((trace, token, item))
    };
    let (trace, token, item) = store.access(|db| target(db))?;
    // A retry uses the experiment's original reference, even if the dataset
    // has changed. An explicit expectedOutput still takes precedence.
    let score = score_trace(
        store,
        project,
        &trace,
        &evaluator,
        payload
            .get("expectedOutput")
            .or_else(|| item.as_ref()?.get("expectedOutput"))
            .unwrap_or(&Value::Null),
    )
    .await?;
    store.transaction(|tx| {
        let (current, reservation, attached) = target(tx)?;
        ensure!(
            current.source == trace.source
                && current.start_ns == trace.start_ns
                && current.input == trace.input
                && current.output == trace.output
                && reservation == token
                && attached == item,
            "Evaluation target changed while evaluating"
        );
        // A successful manual retry supersedes an interrupted automatic run.
        tx.execute(
            "DELETE FROM legacy_evaluation_claims WHERE project=?1 AND trace=?2 AND evaluator=?3",
            params![project, trace.id, evaluator_id],
        )?;
        let score = Store::put_score_on(tx, project, score)?;
        if let Some(item) = item {
            experiments::record_manual_score(tx, project, &item, evaluator_id, &score)?;
        }
        Ok(score)
    })
}

pub(crate) struct Claim {
    evaluator: Value,
    trace: String,
    token: String,
}

impl Claim {
    pub(crate) fn evaluator_id(&self) -> Result<&str> {
        required(&self.evaluator, "id")
    }

    // Older experiment items have no evaluationStatus. A missing score alone
    // is not evidence that the experiment actually started an evaluation.
    pub(crate) fn pending_evaluator(
        tx: &Transaction<'_>,
        project: &str,
        trace: &str,
        reference: &str,
    ) -> Result<Option<String>> {
        let evaluator = read_resource(tx, project, "evaluators", reference)?;
        let id = evaluator
            .as_ref()
            .and_then(|row| row["id"].as_str())
            .unwrap_or(reference);
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM legacy_evaluation_claims
             WHERE project=?1 AND trace=?2 AND evaluator=?3)",
            params![project, trace, id],
            |row| row.get(0),
        )?;
        Ok(pending.then(|| id.to_owned()))
    }

    pub(crate) fn reserve(
        tx: &Transaction<'_>,
        project: &str,
        trace: &str,
        evaluator: Value,
    ) -> Result<Option<Self>> {
        // Resolve aliases first. A rule naming an evaluator by ID and an
        // experiment using its display name must contend for the same key.
        let id = required(&evaluator, "id")?;
        let token = Uuid::new_v4().to_string();
        let changed = tx.execute(
            "INSERT OR IGNORE INTO legacy_evaluation_claims(project,trace,evaluator,token)
             SELECT ?1,?2,?3,?4 WHERE NOT EXISTS(
                SELECT 1 FROM scores WHERE project=?1 AND id=?5
             )",
            params![project, trace, id, token, score_id(trace, id)],
        )?;
        Ok((changed == 1).then(|| Self {
            evaluator,
            trace: trace.to_owned(),
            token,
        }))
    }

    pub(crate) async fn run(
        &self,
        store: &Store,
        project: &str,
        expected: &Value,
    ) -> Result<Value> {
        let trace = store
            .trace(project, &self.trace)?
            .context("Trace not found")?;
        score_trace(store, project, &trace, &self.evaluator, expected).await
    }

    // Commit the score alongside any experiment result. Keep the reservation on
    // failure or interruption because the provider may already have billed it.
    pub(crate) fn finish(
        self,
        tx: &Transaction<'_>,
        project: &str,
        score: Value,
    ) -> Result<Option<Value>> {
        let owned = tx.execute(
            "DELETE FROM legacy_evaluation_claims
             WHERE project=?1 AND trace=?2 AND evaluator=?3 AND token=?4",
            params![
                project,
                self.trace,
                required(&self.evaluator, "id")?,
                self.token
            ],
        )?;
        if owned == 0 {
            // A manual retry may already have won, or the trace was deleted.
            // Discard the stale response without aborting the rest of the batch.
            return Store::score_on(tx, project, required(&score, "id")?);
        }
        Store::put_score_on(tx, project, score).map(Some)
    }
}

pub(super) async fn evaluate_automatic(
    store: &Store,
    project: &str,
    trace: &str,
    reference: &str,
) -> Result<()> {
    let claim = store.transaction(|tx| {
        let evaluator =
            read_resource(tx, project, "evaluators", reference)?.context("Evaluator not found")?;
        Claim::reserve(tx, project, trace, evaluator)
    })?;
    if let Some(claim) = claim {
        let score = claim.run(store, project, &Value::Null).await?;
        store.transaction(|tx| claim.finish(tx, project, score))?;
    }
    Ok(())
}

async fn score_trace(
    store: &Store,
    project: &str,
    trace: &Trace,
    evaluator: &Value,
    expected: &Value,
) -> Result<Value> {
    if evaluator["latestVersion"].is_object() || evaluator["type"] == "PLUGIN" {
        bail!("Use an observation or experiment rule for a versioned evaluator");
    }
    let inputs = json!({"input":trace.input,"output":trace.output,"expectedOutput":expected});
    let value = if evaluator["type"] == "code" {
        let source = required(evaluator, "code")?.to_owned();
        tokio::task::spawn_blocking(move || code_score(&source, &inputs)).await??
    } else {
        let provider = store.provider(project, required(evaluator, "provider")?)?;
        let prompt = evaluator["prompt"]
            .as_str()
            .unwrap_or("Score the output between 0 and 1.");
        let request = format!(
            "{prompt}\nRespond with a JSON object containing value (a number) and comment.\n{inputs}"
        );
        let (value, _) = provider.complete(project, None, &request).await?;
        let value = value
            .trim()
            .trim_start_matches("```json")
            .trim_end_matches("```")
            .trim();
        serde_json::from_str::<Value>(value).context("Evaluator returned an invalid score")?
    };
    let score = value
        .get("value")
        .filter(|value| value.is_number() || value.is_string() || value.is_boolean())
        .context("Evaluator did not return a score")?;
    Ok(json!({
        "id": score_id(&trace.id, required(evaluator, "id")?),
        "traceId": trace.id, "name": evaluator["name"], "value": score,
        "comment": value["comment"], "source": "EVAL"
    }))
}

pub(crate) fn code_score(source: &str, inputs: &Value) -> Result<Value> {
    if source.len() > 64 * 1024 {
        bail!("Evaluator code is too large");
    }
    let program = format!("JSON.stringify((({source}))({inputs}))");
    let raw = with_evaluation_runtime(|ctx| {
        ctx.eval::<String, _>(program.as_bytes())
            .context("Evaluator did not finish or returned an unsupported value")
    })?;
    if raw.len() > 128 * 1024 {
        bail!("Evaluator response is too large");
    }
    Ok(serde_json::from_str(&raw)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        evaluation::legacy_poll::poll_until,
        experiments::{queue_experiment, run_experiment},
        model::{Record, now_ns},
        store::DEFAULT_PROJECT,
    };
    use axum::{Json, Router, routing::post};
    use std::{sync::Arc, time::Duration};
    use tokio::{
        sync::{Notify, mpsc},
        time::timeout,
    };

    type Trial = (
        Store,
        Value,
        mpsc::UnboundedReceiver<String>,
        Arc<Notify>,
        tokio::task::JoinHandle<()>,
    );

    async fn delayed_trial(reference: &str) -> Result<Trial> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let (sender, calls) = mpsc::unbounded_channel();
        let proceed = Arc::new(Notify::new());
        let gate = proceed.clone();
        let service = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let gate = gate.clone();
                let sender = sender.clone();
                async move {
                    let prompt = body["messages"][0]["content"].as_str().unwrap().to_owned();
                    sender.send(prompt.clone()).unwrap();
                    gate.notified().await;
                    let text = if prompt == "Question" {
                        "Answer"
                    } else if prompt.contains("Reference answer") {
                        r#"{"value":1,"comment":"with reference"}"#
                    } else {
                        r#"{"value":0}"#
                    };
                    Json(json!({"choices":[{"message":{"content":text}}]}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        let provider = store.configure_provider(project, json!({
            "name":"fixture", "model":"fixture","format":"openai","baseUrl":format!("http://{address}/v1")
        }))?;
        let dataset = store.put_resource(project, "datasets", json!({"name":"test"}))?;
        store.put_resource(
            project,
            "dataset-items",
            json!({
                "datasetId":dataset["id"],"input":"Question","expectedOutput":"Reference answer"
            }),
        )?;
        store.put_resource(
            project,
            "evaluators",
            json!({
                "id":"judge","name":"Review","provider":provider["id"]
            }),
        )?;
        let job = queue_experiment(
            &store,
            project,
            json!({
                "name":"Trial","datasetId":dataset["id"],"provider":provider["id"],"evaluator":reference
            }),
        )?;
        Ok((store, job, calls, proceed, server))
    }

    #[tokio::test]
    async fn slow_experiment_and_matching_rule_share_one_reference_aware_request() -> Result<()> {
        let project = DEFAULT_PROJECT;
        let (store, job, mut calls, proceed, server) = delayed_trial("Review").await?;
        store.put_resource(
            project,
            "evaluators",
            json!({
                "id":"other","name":"Other","type":"code","code":"() => ({value:2})"
            }),
        )?;
        for evaluator in ["judge", "other"] {
            store.put_resource(
                project,
                "evaluation-rules",
                json!({
                    "id":evaluator,"evaluator":evaluator,"source":"Experiment","cursorNs":1
                }),
            )?;
        }
        let worker_store = store.clone();
        let trial = tokio::spawn(async move { run_experiment(&worker_store, project, &job).await });
        let limit = Duration::from_secs(10);
        assert_eq!(
            timeout(limit, calls.recv()).await?.as_deref(),
            Some("Question")
        );
        // Advance the rule past the experiment's start while generation is blocked.
        poll_until(&store, project, now_ns()).await?;
        proceed.notify_one();
        let prompt = timeout(limit, calls.recv()).await?.unwrap();
        assert!(prompt.contains("Reference answer"));
        let item = &store.resources(project, "experiment-items")?[0];
        let trace = required(item, "traceId")?;
        let (observations, _) = store.observations(project, Some(trace), None, 1, 0)?;
        assert_eq!(
            store.experiment_context(project, &observations[0])?["expectedOutput"],
            "Reference answer"
        );
        // The rule sees the trace while the experiment is still waiting on its
        // judge. Its other evaluator can proceed, but a second model call would hang.
        timeout(limit, poll_until(&store, project, now_ns() + 1)).await??;
        assert!(calls.try_recv().is_err());
        let scores = store.scores(project, Some(trace), None, 10, 0)?.0;
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0]["value"], 2);
        proceed.notify_one();
        let outcome = timeout(limit, trial).await??;
        outcome?;
        let score = store.score(project, &score_id(trace, "judge"))?.unwrap();
        assert_eq!(score["value"], 1);
        assert_eq!(score["comment"], "with reference");
        assert_eq!(
            store.resources(project, "experiment-items")?[0]["score"],
            score
        );
        timeout(limit, evaluate_automatic(&store, project, trace, "Review")).await??;
        assert!(calls.try_recv().is_err());
        assert_eq!(store.scores(project, Some(trace), None, 0, 0)?.1, 2);
        assert!(store.resources(project, "evaluation-errors")?.is_empty());
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn restored_judge_resolves_the_missing_id_or_name_and_uses_the_reference() -> Result<()> {
        let project = DEFAULT_PROJECT;
        for (reference, retry) in [("judge", "Review"), ("Review", "judge")] {
            let (store, job, _calls, proceed, server) = delayed_trial(reference).await?;
            let judge = store.resource(project, "evaluators", "judge")?.unwrap();
            store.delete_resource(project, "evaluators", "judge")?;
            proceed.notify_one();
            run_experiment(&store, project, &job).await?;
            let item = &store.resources(project, "experiment-items")?[0];
            assert_eq!(item["evaluationError"], "Evaluator not found");
            store.put_resource(project, "evaluators", judge)?;
            proceed.notify_one();
            let score = evaluate_trace(
                &store,
                project,
                &json!({
                    "traceId":item["traceId"], "evaluator":retry
                }),
            )
            .await?;
            assert_eq!(score["value"], 1);
            let saved = &store.resources(project, "experiment-items")?[0];
            assert_eq!(saved["score"], score);
            assert_eq!(saved["evaluatorId"], "judge");
            assert!(saved["evaluationError"].is_null());
            assert_eq!(
                store.resources(project, "experiments")?[0]["status"],
                "Complete"
            );
            server.abort();
        }
        Ok(())
    }

    #[tokio::test]
    async fn late_scores_cannot_resolve_a_changed_experiment_or_remove_its_claim() -> Result<()> {
        let project = DEFAULT_PROJECT;
        let (store, job, mut calls, proceed, server) = delayed_trial("Review").await?;
        let limit = Duration::from_secs(5);
        let worker = store.clone();
        let run = tokio::spawn(async move { run_experiment(&worker, project, &job).await });
        proceed.notify_one();
        assert_eq!(timeout(limit, calls.recv()).await?.unwrap(), "Question");
        assert!(
            timeout(limit, calls.recv())
                .await?
                .unwrap()
                .contains("Reference answer")
        );
        let item = &store.resources(project, "experiment-items")?[0];
        let trace = required(item, "traceId")?;
        let change_reference = |text: &str| {
            store.put_resource(
                project,
                "experiment-items",
                json!({"id":item["id"],"expectedOutput":text}),
            )
        };
        change_reference("edited reference")?;
        proceed.notify_one();
        let completed = timeout(limit, run).await??;
        completed?;
        let failed = &store.resources(project, "experiment-items")?[0];
        assert_eq!(failed["status"], "Partial");
        assert!(
            failed["evaluationError"]
                .as_str()
                .unwrap()
                .contains("reference changed")
        );
        assert!(store.score(project, &score_id(trace, "judge"))?.is_none());

        for change in ["reference", "output", "replace", "delete"] {
            let worker = store.clone();
            let payload = json!({"traceId":trace,"evaluator":"judge"});
            let retry =
                tokio::spawn(async move { evaluate_trace(&worker, project, &payload).await });
            timeout(limit, calls.recv()).await?.unwrap();
            let mut source = store.trace(project, trace)?.unwrap();
            if change == "reference" {
                change_reference("revised again")?;
            } else {
                if change == "output" {
                    source.output = json!("new output");
                } else {
                    store.access(|db| {
                        db.execute(
                            "DELETE FROM traces WHERE project=?1 AND id=?2",
                            params![project, trace],
                        )?;
                        Ok(())
                    })?;
                }
                if change != "delete" {
                    store.ingest(
                        project,
                        &[Record {
                            trace: source,
                            root: true,
                            observation: None,
                        }],
                    )?;
                }
            }
            proceed.notify_one();
            assert!(timeout(limit, retry).await??.is_err(), "{change}");
            assert!(store.score(project, &score_id(trace, "judge"))?.is_none());
            let saved = &store.resources(project, "experiment-items")?[0];
            assert_eq!(saved["evaluationError"], failed["evaluationError"]);
            assert_eq!(
                store.resources(project, "experiments")?[0]["status"],
                "Partial"
            );
            if matches!(change, "reference" | "output") {
                assert!(
                    store
                        .transaction(|tx| Claim::pending_evaluator(tx, project, trace, "judge"))?
                        .is_some()
                );
            }
        }
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn late_automatic_result_preserves_a_manual_retry() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        store.ingest(
            project,
            &[Record {
                trace: Trace {
                    id: "trial".into(),
                    ..Default::default()
                },
                observation: None,
                root: true,
            }],
        )?;
        let evaluator = store.put_resource(
            project,
            "evaluators",
            json!({
                "id":"compare", "name":"Compare", "type":"code",
                "code":"({expectedOutput}) => ({value: expectedOutput})"
            }),
        )?;
        let claim = store
            .transaction(|tx| Claim::reserve(tx, project, "trial", evaluator))?
            .unwrap();
        let late = claim.run(&store, project, &json!(1)).await?;
        let manual = evaluate_trace(
            &store,
            project,
            &json!({
                "traceId":"trial", "evaluator":"Compare", "expectedOutput":2
            }),
        )
        .await?;
        let committed = store.transaction(|tx| claim.finish(tx, project, late))?;
        assert_eq!(committed.as_ref(), Some(&manual));
        assert_eq!(
            store.score(project, &score_id("trial", "compare"))?,
            Some(manual)
        );
        Ok(())
    }

    #[test]
    fn reservations_are_scoped_to_the_trace_and_project_and_survive_reopen() -> Result<()> {
        let root = tempfile::tempdir()?;
        let db = root.path().join("store.sqlite");
        let store = Store::open(&db)?;
        let other = store.create_project("Other")?;
        let insert = |store: &Store, project: &str| {
            store.ingest(
                project,
                &[Record {
                    trace: Trace {
                        id: "same".into(),
                        ..Default::default()
                    },
                    root: true,
                    observation: None,
                }],
            )
        };
        let reserve = |store: &Store, project: &str| {
            store.transaction(|tx| Claim::reserve(tx, project, "same", json!({"id":"eval"})))
        };
        for project in [DEFAULT_PROJECT, &other.id] {
            insert(&store, project)?;
            assert!(reserve(&store, project)?.is_some());
            assert!(reserve(&store, project)?.is_none());
        }
        drop(store);
        let store = Store::open(&db)?;
        assert!(reserve(&store, DEFAULT_PROJECT)?.is_none());
        store.access(|db| {
            db.execute(
                "DELETE FROM traces WHERE project=?1 AND id='same'",
                [DEFAULT_PROJECT],
            )?;
            Ok(())
        })?;
        insert(&store, DEFAULT_PROJECT)?;
        assert!(reserve(&store, DEFAULT_PROJECT)?.is_some());
        assert!(reserve(&store, &other.id)?.is_none());
        Ok(())
    }
}
