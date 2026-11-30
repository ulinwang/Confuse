use crate::{
    desktop::required,
    model::{iso, now_ns},
    providers::{Completion, record_completion},
    store::Store,
    workspace::with_evaluation_runtime,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

const MAX_SOURCE: usize = 262_144;
const MAX_RESULT: usize = 131_072;
const MAX_INPUT: usize = 1_048_576;
const MAX_SCORES: usize = 100;

fn wrapper(source: &str) -> String {
    format!("(function () {{ 'use strict';\n{source}\n;\nreturn evaluate;\n}})")
}

pub(super) fn normalize(input: &Value) -> Result<Value> {
    let source = required(input, "sourceCode")?;
    let javascript = required(input, "sourceJavaScript")?;
    if input["sourceCodeLanguage"] != "TYPESCRIPT"
        || source.trim().is_empty()
        || source.len() > MAX_SOURCE
        || javascript.len() > MAX_SOURCE
    {
        bail!("Provide a TypeScript evaluator of at most 256 KiB");
    }
    let code = wrapper(javascript);
    with_evaluation_runtime(|ctx| {
        ctx.eval::<rquickjs::Function, _>(code.as_bytes())
            .context("The evaluator must define a valid evaluate function")?;
        Ok(())
    })?;
    Ok(json!({
        "type":"CODE","sourceCode":source,"sourceCodeLanguage":"TYPESCRIPT","sourceJavaScript":javascript,
        "vars":[],"prompt":null,"promptMessages":null,"provider":null,"model":null,"variableMapping":null,
        "modelParams":null,"outputDefinition":null,
    }))
}

fn execute(source: &str, input: &Value) -> Result<Value> {
    let serialized = serde_json::to_vec(input)?;
    if source.len() > MAX_SOURCE || serialized.len() > MAX_INPUT {
        bail!("The evaluator source or sample exceeds the local runtime limit");
    }
    let code = wrapper(source);
    let raw = with_evaluation_runtime(|ctx| {
        let compiled: rquickjs::Function = ctx.eval(code.as_bytes())?;
        let evaluate: rquickjs::Function = compiled.call(())?;
        let sample = ctx.json_parse(serialized)?;
        let mut result: rquickjs::Value = evaluate.call((sample,))?;
        if let Some(promise) = result.as_promise() {
            result = promise.finish()?;
        }
        ctx.json_stringify(result)?
            .context("The evaluator returned a value that cannot be serialized")?
            .to_string()
            .context("Invalid evaluator result")
    })
    .context("The TypeScript evaluator failed or timed out")?;
    if raw.len() > MAX_RESULT {
        bail!("The evaluator result is too large");
    }
    let object: Value = serde_json::from_str(&raw)?;
    let output = object["scores"]
        .as_array()
        .filter(|scores| scores.len() <= MAX_SCORES)
        .context("Return an object with an array of at most 100 scores")?;
    Ok(json!({"scores":output.iter().map(score).collect::<Result<Vec<_>>>()?}))
}

fn score(input: &Value) -> Result<Value> {
    let name = required(input, "name")?.trim();
    if name.is_empty() || name.chars().count() > 500 {
        bail!("Every score needs a name");
    }
    let value = &input["value"];
    let data_type = input["dataType"].as_str().unwrap_or_else(|| {
        if value.is_number() {
            "NUMERIC"
        } else {
            "CATEGORICAL"
        }
    });
    let normalized = match data_type {
        "NUMERIC" if value.is_number() => value.clone(),
        "CATEGORICAL" | "TEXT"
            if value
                .as_str()
                .is_some_and(|text| text.len() <= 50000 && !text.is_empty()) =>
        {
            value.clone()
        }
        "BOOLEAN" => {
            let result = value
                .as_bool()
                .or_else(|| match value.as_i64() {
                    Some(0) => Some(false),
                    Some(1) => Some(true),
                    _ => None,
                })
                .or_else(
                    || match value.as_str()?.trim().to_ascii_lowercase().as_str() {
                        "0" | "false" => Some(false),
                        "1" | "true" => Some(true),
                        _ => None,
                    },
                )
                .context("Boolean evaluator scores need a true or false value")?;
            json!(i64::from(result))
        }
        _ => bail!("The score value does not match {data_type}"),
    };
    if (!input["comment"].is_null() && !input["comment"].is_string())
        || (!input["configId"].is_null() && !input["configId"].is_string())
        || (!input["metadata"].is_null() && !input["metadata"].is_object())
    {
        bail!("Invalid score comment, configuration, or metadata");
    }
    Ok(
        json!({"name":name,"value":normalized,"dataType":data_type,"comment":input["comment"],
        "configId":input["configId"],"metadata":input["metadata"]}),
    )
}

pub(super) async fn run(
    store: &Store,
    project: &str,
    evaluator: Option<&str>,
    definition: &Value,
    sample: &Value,
) -> Result<Value> {
    let experiment = (sample["experimentId"].is_string() || sample["isExperimentItemRootSpan"]==true)
        .then(||json!({"itemExpectedOutput":sample["experimentItemExpectedOutput"],"itemMetadata":sample["experimentItemMetadata"]}));
    let input = json!({"observation":{"input":sample["input"],"output":sample["output"],"metadata":sample["metadata"],
        "toolCalls":sample["toolCalls"].as_array().cloned().unwrap_or_default()}, "experiment":experiment});
    let code = required(definition, "sourceJavaScript")?.to_owned();
    let payload = input.clone();
    let start = now_ns();
    let output = tokio::task::spawn_blocking(move || execute(&code, &payload)).await?;
    let execution = record_completion(
        store,
        project,
        Completion {
            source: super::evaluators::INTERNAL_SOURCE,
            name: "Evaluate code".to_owned(),
            environment: Some("langfuse-code-eval"),
            observation_kind: Some("EVALUATOR"),
            input,
            output: output.as_ref().ok().cloned().unwrap_or_default(),
            error: output.as_ref().err().map(ToString::to_string),
            metadata: json!({"evaluatorId":evaluator}),
            start,
            ..Default::default()
        },
    )?;
    Ok(match output {
        Ok(output) => {
            json!({"success":true,"scores":output["scores"],"result":output,"executionTraceId":execution,
            "executionTraceFromTimestamp":iso(start),"estimatedCostUsd":0.0,"variables":[]})
        }
        Err(error) => {
            json!({"success":false,"error":{"code":"INVALID_RESULT","message":error.to_string(),"retryable":false},
            "executionTraceId":execution,"executionTraceFromTimestamp":iso(start),"variables":[]})
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_code_evaluator_accepts_async_scores_and_has_no_host_bindings() {
        let source = r#"
            async function evaluate(ctx) {
                const value = await Promise.resolve(ctx.observation.input === ctx.observation.output);
                return {scores: [{name: "Match", value, dataType: "BOOLEAN"},
                    {name: "Isolated", value: typeof fetch === "undefined" && typeof require === "undefined"
                       && typeof process === "undefined" && typeof std === "undefined", dataType: "BOOLEAN"}]};
            }
        "#;
        let resolved = execute(
            source,
            &json!({"observation":{"input":"test","output":"test"}}),
        )
        .unwrap();
        assert_eq!(resolved["scores"][0]["value"], 1);
        assert_eq!(resolved["scores"][1]["value"], 1);
        assert!(execute("function evaluate() { while (true) {} }", &json!({})).is_err());
    }
}
