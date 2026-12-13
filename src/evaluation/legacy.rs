//! Adapter for the original trace-level, single-score workspace contract.
use crate::shared::script::with_evaluation_runtime;
use crate::{model::stable_id, shared::required, store::Store};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub(crate) async fn evaluate_trace(store: &Store, project: &str, payload: &Value) -> Result<Value> {
    let trace_id = required(payload, "traceId")?;
    let trace = store.trace(project, trace_id)?.context("Trace not found")?;
    let evaluator = store
        .resource(project, "evaluators", required(payload, "evaluator")?)?
        .context("Evaluator not found")?;
    if evaluator["latestVersion"].is_object() || evaluator["type"] == "PLUGIN" {
        bail!("Use an observation or experiment rule for a versioned evaluator");
    }
    let inputs = json!({"input":trace.input,"output":trace.output,"expectedOutput":payload["expectedOutput"]});
    let value = if evaluator["type"] == "code" {
        let source = required(&evaluator, "code")?.to_owned();
        tokio::task::spawn_blocking(move || code_score(&source, &inputs)).await??
    } else {
        let provider = store.provider(project, required(&evaluator, "provider")?)?;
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
    let evaluator_id = evaluator["id"].as_str().unwrap_or_default();
    store.put_score(
        project,
        json!({"id":stable_id(&["evaluator",trace_id,evaluator_id],16),"traceId":trace_id,
        "name":evaluator["name"],"value":score,"comment":value["comment"],"source":"EVAL"}),
    )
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
