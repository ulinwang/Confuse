//! A single provider contract for definition writes, tests and background runs.
//! Extension package discovery and permissions belong to the plugin host.
use super::{INTERNAL_SOURCE, code, judge, rules::Job};
use crate::{
    model::now_ns,
    plugins,
    providers::{Completion, record_completion},
    shared::required,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

struct Request<'a> {
    store: &'a Store,
    project: &'a str,
    trace: Completion,
    definition: &'a Value,
    sample: &'a Value,
    mapping: &'a Value,
    before_send: &'a (dyn Fn(&Connection) -> Result<()> + Send + Sync),
}

type Execution<'a> = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>>;

struct Provider {
    kind: &'static str,
    environment: &'static str,
    normalize: fn(&Store, &str, &Value) -> Result<Value>,
    uses_model: fn(&Value) -> bool,
    check: fn(&Connection, &str, &Value) -> Result<()>,
    run: for<'a> fn(Request<'a>) -> Execution<'a>,
}

const PROVIDERS: &[Provider] = &[
    Provider {
        kind: "LLM_AS_JUDGE",
        environment: "langfuse-llm-as-a-judge",
        normalize: |_, _, definition| judge::normalize(definition),
        uses_model: |_| true,
        check: |_, _, _| Ok(()),
        run: |r| {
            Box::pin(judge::run(
                r.store,
                r.project,
                r.trace,
                r.definition,
                r.sample,
                r.mapping,
                r.before_send,
            ))
        },
    },
    Provider {
        kind: "CODE",
        environment: "langfuse-code-eval",
        normalize: |_, _, definition| code::normalize(definition),
        uses_model: |_| false,
        check: |_, _, _| Ok(()),
        run: |r| {
            Box::pin(code::run(
                r.store,
                r.project,
                r.trace,
                r.definition,
                r.sample,
            ))
        },
    },
    Provider {
        kind: "PLUGIN",
        environment: "confuse-plugin-eval",
        normalize: plugins::normalize,
        uses_model: |definition| definition["usesModel"] == true,
        check: plugins::check,
        run: |r| {
            Box::pin(plugins::run(
                r.store,
                r.project,
                r.trace,
                r.definition,
                r.sample,
                r.before_send,
            ))
        },
    },
];

fn resolve(definition: &Value) -> Result<&'static Provider> {
    let kind = required(definition, "type")?;
    PROVIDERS
        .iter()
        .find(|provider| provider.kind == kind)
        .context("Unknown evaluator type")
}

pub(super) fn normalize(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let provider = resolve(input)?;
    ensure!(
        provider.kind == "PLUGIN" || input["plugin"].is_null(),
        "Invalid evaluator plugin binding"
    );
    (provider.normalize)(store, project, input)
}

pub(super) fn uses_model(definition: &Value) -> bool {
    resolve(definition).is_ok_and(|provider| (provider.uses_model)(definition))
}

pub(super) fn check(conn: &Connection, project: &str, definition: &Value) -> Result<()> {
    (resolve(definition)?.check)(conn, project, definition)
}

// A worker holds a snapshot of the sample while the provider runs. Observation
// IDs alone are not unique across traces or projects.
pub(super) fn ensure_target(conn: &Connection, project: &str, sample: &Value) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM observations o JOIN traces t ON t.project=o.project AND t.id=o.trace
            WHERE o.project=?1 AND o.trace=?2 AND o.id=?3
        )",
        params![
            project,
            required(sample, "traceId")?,
            required(sample, "id")?
        ],
        |row| row.get(0),
    )?;
    ensure!(
        exists,
        "Evaluation target trace or observation no longer exists"
    );
    Ok(())
}

// Authorizations may be revoked and reissued between running the provider
// and committing its results. A replacement grant cannot publish old scores.
pub(super) fn check_result(
    conn: &Connection,
    project: &str,
    definition: &Value,
    result: &Value,
) -> Result<()> {
    if definition["type"] == "PLUGIN" {
        ensure!(
            result["_pluginEpoch"] == plugins::epoch(conn, project, definition)?,
            "Plugin authorization changed during evaluation"
        );
        return Ok(());
    }
    check(conn, project, definition)
}

pub(super) async fn evaluate(
    store: &Store,
    project: &str,
    evaluator: Option<&str>,
    definition: &Value,
    sample: &Value,
    mapping: &Value,
    job: Option<Job<'_>>,
) -> Result<Value> {
    let provider = resolve(definition)?;
    let mut metadata = json!({"evaluatorId":evaluator});
    if provider.kind == "PLUGIN" {
        metadata["plugin"] = definition["plugin"].clone();
    }
    // Only a live rule owns executions shown by the rule's View traces action.
    match job {
        Some(Job::Live(rule)) => metadata["evaluationRuleId"] = rule["id"].clone(),
        Some(Job::Backfill(batch)) => metadata["evaluationBackfillId"] = batch["id"].clone(),
        None => {}
    }
    let start = now_ns();
    let trace = || Completion {
        source: INTERNAL_SOURCE,
        environment: Some(provider.environment),
        metadata: metadata.clone(),
        start,
        ..Default::default()
    };
    let result = (provider.run)(Request {
        store,
        project,
        trace: trace(),
        definition,
        sample,
        mapping,
        before_send: &|db| {
            if let Some(job) = job {
                job.ensure_current(db, project)?;
                ensure_target(db, project, sample)?;
            }
            Ok(())
        },
    })
    .await;
    // Resolution, mapping and transport errors may precede the provider's own
    // completion. Keep failed jobs discoverable even when no score was produced.
    match result {
        Err(error) if job.is_some() => {
            let id = record_completion(
                store,
                project,
                Completion {
                    name: "Evaluate".into(),
                    observation_kind: Some("EVALUATOR"),
                    error: Some(error.to_string()),
                    ..trace()
                },
            )?;
            Ok(json!({"success":false,"error":error.to_string(),"executionTraceId":id}))
        }
        other => other,
    }
}
