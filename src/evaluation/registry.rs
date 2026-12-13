//! A single provider contract for definition writes, tests and background runs.
//! Extension package discovery and permissions belong to the plugin host.
use super::{code, judge};
use crate::{plugins, shared::required, store::Store};
use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::Value;
use std::{future::Future, pin::Pin};

struct Request<'a> {
    store: &'a Store,
    project: &'a str,
    evaluator: Option<&'a str>,
    definition: &'a Value,
    sample: &'a Value,
    mapping: &'a Value,
    before_send: &'a (dyn Fn(&Connection) -> Result<()> + Send + Sync),
}

type Execution<'a> = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>>;

struct Provider {
    kind: &'static str,
    normalize: fn(&Store, &str, &Value) -> Result<Value>,
    uses_model: fn(&Value) -> bool,
    check: fn(&Connection, &str, &Value) -> Result<()>,
    run: for<'a> fn(Request<'a>) -> Execution<'a>,
}

const PROVIDERS: &[Provider] = &[
    Provider {
        kind: "LLM_AS_JUDGE",
        normalize: |_, _, definition| judge::normalize(definition),
        uses_model: |_| true,
        check: |_, _, _| Ok(()),
        run: |r| {
            Box::pin(judge::run(
                r.store,
                r.project,
                r.evaluator,
                r.definition,
                r.sample,
                r.mapping,
                r.before_send,
            ))
        },
    },
    Provider {
        kind: "CODE",
        normalize: |_, _, definition| code::normalize(definition),
        uses_model: |_| false,
        check: |_, _, _| Ok(()),
        run: |r| {
            Box::pin(code::run(
                r.store,
                r.project,
                r.evaluator,
                r.definition,
                r.sample,
            ))
        },
    },
    Provider {
        kind: "PLUGIN",
        normalize: plugins::normalize,
        uses_model: |definition| definition["usesModel"] == true,
        check: plugins::check,
        run: |r| {
            Box::pin(plugins::run(
                r.store,
                r.project,
                r.evaluator,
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
    before_send: &(dyn Fn(&Connection) -> Result<()> + Send + Sync),
) -> Result<Value> {
    (resolve(definition)?.run)(Request {
        store,
        project,
        evaluator,
        definition,
        sample,
        mapping,
        before_send,
    })
    .await
}
