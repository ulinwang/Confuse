use super::catalog::{DEFAULT_MODEL, SETTINGS};
use crate::{
    model::{cost_total, stable_id},
    providers::{Completion, Provider, record_completion},
    resources::string_list,
    shared::required,
    store::Store,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn references(template: &str) -> impl Iterator<Item = &str> {
    template
        .split("{{")
        .skip(1)
        .filter_map(|piece| piece.split_once("}}").map(|(var, _)| var.trim()))
        .filter(|var| !var.is_empty())
}

pub(super) fn normalize(input: &Value) -> Result<Value> {
    let messages = input["promptMessages"]
        .as_array()
        .filter(|messages| !messages.is_empty() && messages.len() <= 100)
        .context("Add evaluator messages")?;
    let mut vars = Vec::new();
    let mut prompt = Vec::new();
    for message in messages {
        let content = required(message, "content")?;
        if !matches!(
            message["role"].as_str(),
            Some("user" | "system" | "assistant")
        ) {
            bail!("Invalid evaluator message role");
        }
        for variable in references(content) {
            if !vars.contains(&variable) {
                vars.push(variable);
            }
        }
        prompt.push(content);
    }
    if prompt.iter().map(|message| message.len()).sum::<usize>() > 256 * 1024 {
        bail!("Evaluator messages are too large");
    }
    let mapping = &input["variableMapping"];
    if !mapping.is_null() && !mapping.is_array() {
        bail!("Invalid evaluator variable mapping");
    }
    for entry in mapping.as_array().into_iter().flatten() {
        if !vars.contains(&required(entry, "templateVariable")?) {
            bail!("A mapping names a variable absent from the evaluator prompt");
        }
        if !matches!(
            required(entry, "selectedColumnId")?,
            "input"
                | "output"
                | "metadata"
                | "toolCalls"
                | "threads"
                | "experimentItemExpectedOutput"
                | "experimentItemMetadata"
        ) {
            bail!("A variable uses a field that cannot be evaluated");
        }
    }
    let output = &input["outputDefinition"];
    match output["dataType"].as_str() {
        Some("NUMERIC") => {
            if output["score"]["minValue"]
                .as_f64()
                .zip(output["score"]["maxValue"].as_f64())
                .is_some_and(|(min, max)| min > max)
            {
                bail!("Minimum score exceeds the maximum");
            }
        }
        Some("BOOLEAN") => {}
        Some("CATEGORICAL") => {
            let categories = string_list(&output["score"]["categories"]);
            let distinct = categories
                .iter()
                .map(|text| text.trim())
                .collect::<BTreeSet<_>>();
            if categories.len() < 2 || categories.len() != distinct.len() || distinct.contains("") {
                bail!("Choose at least two distinct score categories");
            }
        }
        _ => bail!("Invalid score output type"),
    }
    let config = &input["modelConfig"];
    let (provider, model) = if config.is_null() {
        (None, None)
    } else {
        let provider = required(config, "provider")?.trim();
        let model = required(config, "model")?.trim();
        if provider.is_empty() || model.is_empty() {
            bail!("Choose an evaluator connection and model");
        }
        (Some(provider), Some(model))
    };
    Ok(
        json!({"type":"LLM_AS_JUDGE","prompt":prompt.join("\n\n"),"promptMessages":messages,
        "provider":provider,"model":model,"modelParams":config["modelParams"],"vars":vars,
        "variableMapping":mapping,"outputDefinition":output}),
    )
}

pub(crate) fn fetch_default(store: &Store, project: &str) -> Result<Value> {
    Ok(store
        .resource(project, SETTINGS, DEFAULT_MODEL)?
        .unwrap_or_default())
}

pub(crate) async fn set_default(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let provider = store.provider(project, required(input, "provider")?)?;
    let model = required(input, "model")?.trim();
    if model.is_empty() || model.chars().count() > 500 {
        bail!("A model is required");
    }
    provider
        .complete_messages(
            project,
            Some(model),
            &[json!({"role":"user","content":"Reply with OK."})],
            &input["modelParams"],
        )
        .await?;
    store.put_resource(
        project,
        SETTINGS,
        json!({"id":DEFAULT_MODEL,"provider":provider.name,
                "adapter":provider.format,"model":model,"modelParams":input["modelParams"]}),
    )
}

pub(crate) fn delete_default(store: &Store, project: &str) -> Result<Value> {
    store.delete_resource(project, SETTINGS, DEFAULT_MODEL)?;
    Ok(json!({"success":true}))
}

fn model(store: &Store, project: &str, definition: &Value) -> Result<(Provider, String, Value)> {
    let fallback;
    let config = if definition["provider"].is_string() {
        definition
    } else {
        fallback = store
            .resource(project, SETTINGS, DEFAULT_MODEL)?
            .context("Choose a project default evaluation model")?;
        &fallback
    };
    Ok((
        store.provider(project, required(config, "provider")?)?,
        required(config, "model")?.to_owned(),
        config["modelParams"].clone(),
    ))
}

// A judge may inherit both the connection and the inference parameters.
// Capture the resolved values used for this request, even if defaults change
// while the response is in flight.
fn quote_digest(
    definition: &Value,
    provider: &Provider,
    model: &str,
    parameters: &Value,
) -> String {
    let mut config = json!([
        definition,
        provider.completion_fingerprint(),
        model,
        parameters
    ]);
    config.sort_all_objects();
    stable_id(&["judge-definition-v1", &config.to_string()], 32)
}

pub(super) fn current_quote_digest(
    store: &Store,
    project: &str,
    definition: &Value,
) -> Result<String> {
    let (provider, model, parameters) = model(store, project, definition)?;
    Ok(quote_digest(definition, &provider, &model, &parameters))
}

pub(crate) async fn suggest(
    store: &Store,
    project: &str,
    input: &Value,
    name: bool,
) -> Result<Value> {
    if input["definition"]["type"] == "PLUGIN" || input["definition"]["plugin"].is_object() {
        bail!("Plugin definitions do not support model suggestions");
    }
    let (connection, model, _) = model(store, project, &Value::Null)?;
    let label = if name {
        "a name of up to six words"
    } else {
        "one short sentence describing the evaluator"
    };
    let content = &input["definition"];
    let prompt =
        format!("Given this evaluator definition, return {label} as plain text.\n{content}");
    let (answer, _) = connection.complete(project, Some(&model), &prompt).await?;
    Ok(json!(
        answer
            .trim()
            .chars()
            .take(if name { 100 } else { 2000 })
            .collect::<String>()
    ))
}

fn field_selection(field: &Value, selector: &Value) -> Result<Value> {
    let mut values = vec![field.clone()];
    let Some(path) = selector.as_str().filter(|path| !path.is_empty()) else {
        return Ok(field.clone());
    };
    let mut rest = path
        .trim()
        .strip_prefix('$')
        .context("JSONPath must start with $")?;
    let mut wildcard = false;
    while !rest.is_empty() {
        let (key, next, expand) = if let Some(rest) = rest.strip_prefix('.') {
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            (&rest[..end], &rest[end..], false)
        } else if let Some(rest) = rest.strip_prefix('[') {
            let (key, next) = rest.split_once(']').context("Invalid JSONPath selector")?;
            (key.trim_matches(['\'', '"']), next, key == "*")
        } else {
            bail!("Invalid JSONPath selector");
        };
        if key.is_empty() {
            bail!("Invalid JSONPath selector");
        }
        if expand {
            wildcard = true;
            values = values
                .iter()
                .filter_map(Value::as_array)
                .flatten()
                .cloned()
                .collect();
        } else {
            values = values
                .iter()
                .filter_map(|value| {
                    if value.is_array() {
                        key.parse::<usize>().ok().and_then(|index| value.get(index))
                    } else {
                        value.get(key)
                    }
                })
                .cloned()
                .collect();
        }
        rest = next;
    }
    Ok(if wildcard {
        json!(values)
    } else {
        values.pop().unwrap_or_default()
    })
}

fn substitute(template: &str, values: &[Value]) -> String {
    let mut remaining = template;
    let mut text = String::new();
    while let Some((literal, rest)) = remaining.split_once("{{") {
        text.push_str(literal);
        let Some((key, tail)) = rest.split_once("}}") else {
            text.push_str("{{");
            remaining = rest;
            break;
        };
        if let Some(item) = values.iter().find(|item| item["var"] == key.trim()) {
            let field = &item["value"];
            if let Some(string) = field.as_str() {
                text.push_str(string);
            } else {
                text.push_str(&field.to_string());
            }
        } else {
            text.push_str("{{");
            text.push_str(key);
            text.push_str("}}");
        }
        remaining = tail;
    }
    text.push_str(remaining);
    text
}

fn score_value(output: &Value, raw: &Value) -> Result<Value> {
    let score = &raw["score"];
    let valid = match output["dataType"].as_str() {
        Some("NUMERIC") => score.as_f64().is_some_and(|score| {
            output["score"]["minValue"]
                .as_f64()
                .is_none_or(|min| score >= min)
                && output["score"]["maxValue"]
                    .as_f64()
                    .is_none_or(|max| score <= max)
        }),
        Some("BOOLEAN") => score.is_boolean(),
        Some("CATEGORICAL") => {
            let options = string_list(&output["score"]["categories"]);
            if output["score"]["shouldAllowMultipleMatches"] == true {
                score.as_array().is_some_and(|values| {
                    values.iter().all(|value| {
                        value
                            .as_str()
                            .is_some_and(|text| options.iter().any(|option| option == text))
                    })
                })
            } else {
                score
                    .as_str()
                    .is_some_and(|value| options.iter().any(|option| option == value))
            }
        }
        _ => false,
    };
    if !valid {
        bail!("The model returned a score outside the evaluator's output definition");
    }
    let reasoning = raw["scoreExplanation"]
        .as_str()
        .or_else(|| raw["reasoning"].as_str())
        .context("The model returned no score explanation")?;
    Ok(json!({"score":score,"reasoning":reasoning}))
}

pub(super) async fn run(
    store: &Store,
    project: &str,
    trace: Completion,
    definition: &Value,
    data: &Value,
    mapping: &Value,
    before_send: &(dyn Fn(&rusqlite::Connection) -> Result<()> + Send + Sync),
) -> Result<Value> {
    let (provider, model, parameters) = model(store, project, definition)?;
    let mut variables = Vec::new();
    for var in string_list(&definition["vars"]) {
        let entry = mapping
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["templateVariable"] == var)
            .with_context(|| format!("Choose a field for variable {var}"))?;
        let field = &data[required(entry, "selectedColumnId")?];
        let parsed = field
            .as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let value = field_selection(parsed.as_ref().unwrap_or(field), &entry["jsonSelector"])?;
        variables.push(json!({"var":var,"value":value}));
    }
    let mut messages = definition["promptMessages"].as_array().context("Evaluator has no messages")?.iter()
        .map(|message| json!({"role":message["role"],"content":substitute(message["content"].as_str().unwrap_or_default(),&variables)}))
        .collect::<Vec<_>>();
    let prompt = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if prompt.len() > 1024 * 1024 {
        bail!("The selected input is too large to evaluate");
    }
    let output = &definition["outputDefinition"];
    messages.push(json!({"role":"user","content":format!(
        "Return a single JSON object with score and scoreExplanation (a string). Follow this score definition: {output}"
    )}));
    let (text, usage) = provider
        .complete_messages_checked(project, Some(&model), &messages, &parameters, || {
            store.access(|db| before_send(db))
        })
        .await?;
    let raw_text = text
        .trim()
        .trim_start_matches("```json")
        .trim_end_matches("```")
        .trim();
    let result = serde_json::from_str::<Value>(raw_text)
        .context("The model returned an invalid JSON score")
        .and_then(|raw| score_value(output, &raw));
    let execution = record_completion(
        store,
        project,
        Completion {
            name: "Evaluate".into(),
            model: Some(model.clone()),
            input: json!(messages),
            output: json!(text),
            usage,
            error: result.as_ref().err().map(ToString::to_string),
            ..trace
        },
    )?;
    let cost = store
        .observation(project, &stable_id(&[&execution, "completion"], 8))?
        .and_then(|observation| cost_total(&observation.cost));
    let mut response = json!({"interpolatedPrompt":prompt,"model":model,"provider":provider.name,"variables":variables,
        "executionTraceId":execution,"estimatedCostUsd":cost});
    match result {
        Ok(score) => {
            response["success"] = json!(true);
            response["result"] = score;
            response["_judgeDigest"] =
                json!(quote_digest(definition, &provider, &model, &parameters));
        }
        Err(error) => {
            response["success"] = json!(false);
            response["error"] = json!(error.to_string());
        }
    }
    Ok(response)
}
