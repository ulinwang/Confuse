//! Only this short-lived child evaluates third-party scripts. The parent owns
//! credentials, outbound requests, validation, traces and result persistence.
use super::{Resolved, resolve_saved};
use crate::{
    model::{cost_total, iso, now_ns, stable_id},
    providers::{Completion, record_completion},
    scores::validation::{MAX_RESULT, validate_scores},
    shared::script::with_evaluation_runtime,
    store::Store,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

const INPUT: usize = 1_048_576;
const OUTPUT: usize = MAX_RESULT;
const ENVELOPE: usize = 4 * INPUT;

pub fn worker() -> Result<()> {
    let mut bytes = vec![];
    std::io::stdin()
        .take(ENVELOPE as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= ENVELOPE, "Payload too large");
    let data: Value = serde_json::from_slice(&bytes)?;
    let code = data["code"].as_str().context("Missing script")?;
    let function = match data["stage"].as_str() {
        Some("evaluate") => "evaluate",
        Some("prepare") => "prepare",
        Some("score") => "score",
        _ => bail!("Invalid phase"),
    };
    let source = format!("(function(){{'use strict';\n{code}\n;return {function};}})()");
    let input = serde_json::to_vec(&data["context"])?;
    ensure!(
        input.len() <= INPUT && code.len() <= 262144,
        "Script or sample too large"
    );
    let raw = with_evaluation_runtime(|ctx| {
        let func: rquickjs::Function = ctx.eval(source.as_bytes())?;
        let sample = ctx.json_parse(input)?;
        let mut output: rquickjs::Value = if function == "score" {
            func.call((
                sample,
                data["text"].as_str().context("Missing model output")?,
            ))?
        } else {
            func.call((sample,))?
        };
        if let Some(promise) = output.as_promise() {
            output = promise.finish()?;
        }
        Ok(ctx
            .json_stringify(output)?
            .context("Expected a JSON result")?
            .to_string()?)
    })?;
    ensure!(raw.len() <= OUTPUT, "Result too large");
    std::io::stdout().write_all(raw.as_bytes())?;
    Ok(())
}

async fn invoke(script: &str, stage: &str, input: &Value, text: Option<&str>) -> Result<Value> {
    let request =
        serde_json::to_vec(&json!({"code":script,"stage":stage,"context":input,"text":text}))?;
    ensure!(
        request.len() <= ENVELOPE,
        "Plugin message exceeds the host limit"
    );
    let mut child = Command::new(std::env::current_exe()?)
        .arg("plugin-worker")
        .env_clear()
        .current_dir("/")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().context("Missing plugin input")?;
    let mut stdout = child
        .stdout
        .take()
        .context("Missing plugin output")?
        .take(OUTPUT as u64 + 1);
    timeout(Duration::from_secs(2), async move {
        stdin.write_all(&request).await?;
        drop(stdin);
        let mut bytes = vec![];
        stdout.read_to_end(&mut bytes).await?;
        ensure!(bytes.len() <= OUTPUT, "Plugin result is too large");
        ensure!(
            child.wait().await?.success(),
            "Plugin {stage} failed or exceeded runtime limits"
        );
        serde_json::from_slice(&bytes).context("Invalid plugin output")
    })
    .await
    .context("Plugin execution timed out")?
}

fn context(sample: &Value, config: &Value) -> Value {
    let experiment = (sample["experimentId"].is_string()
        || sample["isExperimentItemRootSpan"] == true)
        .then(|| {
            json!({
                "itemExpectedOutput": sample["experimentItemExpectedOutput"],
                "itemMetadata": sample["experimentItemMetadata"],
            })
        });
    json!({
        "observation": {
            "input": sample["input"],
            "output": sample["output"],
            "metadata": sample["metadata"],
            "toolCalls": sample["toolCalls"].as_array().cloned().unwrap_or_default(),
        },
        "experiment": experiment,
        "config": config,
    })
}

async fn execute(
    store: &Store,
    project: &str,
    plugin: &Resolved,
    input: &Value,
    usage: &mut Value,
    before_send: &(dyn Fn(&rusqlite::Connection) -> Result<()> + Send + Sync),
) -> Result<Value> {
    ensure!(
        serde_json::to_vec(input)?.len() <= INPUT,
        "Plugin input exceeds 1 MiB"
    );
    let raw = if let Some(provider) = &plugin.provider {
        let prepared = invoke(&plugin.script, "prepare", input, None).await?;
        let prompt = prepared
            .as_str()
            .filter(|v| !v.trim().is_empty() && v.len() <= 65536)
            .context("prepare must return a non-empty prompt of at most 64 KiB")?;
        let (text, metrics) = provider
            .plugin_completion(project, prompt, || {
                store.access(|db| {
                    plugin.current(db, project)?;
                    before_send(db)
                })
            })
            .await?;
        *usage = metrics;
        store.access(|db| plugin.current(db, project))?;
        ensure!(
            text.len() <= OUTPUT,
            "Model response exceeds the plugin limit"
        );
        invoke(&plugin.script, "score", input, Some(&text)).await?
    } else {
        invoke(&plugin.script, "evaluate", input, None).await?
    };
    validate_scores(&raw)
}

pub(crate) async fn run(
    store: &Store,
    project: &str,
    evaluator: Option<&str>,
    definition: &Value,
    sample: &Value,
    before_send: &(dyn Fn(&rusqlite::Connection) -> Result<()> + Send + Sync),
) -> Result<Value> {
    let plugin = store.access(|db| resolve_saved(db, project, definition))?;
    let input = context(sample, &plugin.config);
    let start = now_ns();
    let mut usage = Value::Null;
    let output = {
        let work = timeout(
            Duration::from_secs(30),
            execute(store, project, &plugin, &input, &mut usage, before_send),
        );
        tokio::pin!(work);
        loop {
            tokio::select! {
                outcome = &mut work => {
                    break outcome.context("Plugin execution timed out").and_then(|value| value);
                }
                _ = store.plugins_changed().notified() => {},
                // Connections can also change through the SDK. Do not keep
                // polling a revoked provider while waiting for its response.
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
            if let Err(e) = store.access(|db| plugin.current(db, project)) {
                break Err(e);
            }
        }
    };
    let output = output.and_then(|value| {
        store.access(|db| plugin.current(db, project))?;
        Ok(value)
    });
    let trace = record_completion(
        store,
        project,
        Completion {
            source: "Evaluator",
            environment: Some("confuse-plugin-eval"),
            observation_kind: Some("EVALUATOR"),
            name: plugin.item.name.clone(),
            model: plugin.provider.as_ref().map(|p| p.model.clone()),
            usage,
            input: if serde_json::to_vec(&input)?.len() <= INPUT {
                input
            } else {
                Value::Null
            },
            output: output.as_ref().ok().cloned().unwrap_or_default(),
            error: output.as_ref().err().map(ToString::to_string),
            metadata: json!({"evaluatorId":evaluator,"plugin":plugin.binding}),
            start,
            ..Default::default()
        },
    )?;
    let cost = if plugin.provider.is_none() {
        Some(0.)
    } else {
        store
            .observation(project, &stable_id(&[&trace, "completion"], 8))?
            .and_then(|o| cost_total(&o.cost))
    };
    let mut response = json!({
        "executionTraceId": trace,
        "executionTraceFromTimestamp": iso(start),
        "estimatedCostUsd": cost,
        "variables": [],
        "success": output.is_ok()
    });
    match output {
        Ok(result) => {
            response["_pluginEpoch"] = json!(plugin.epoch());
            response["scores"] = result["scores"].clone();
            response["result"] = result;
        }
        Err(e) => {
            response["error"] =
                json!({"code":"PLUGIN_FAILURE","message":e.to_string(),"retryable":false})
        }
    }
    Ok(response)
}
