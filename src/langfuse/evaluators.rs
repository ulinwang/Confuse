use super::{
    code_evaluator, evaluation_rules, fail,
    tracing::{includes, paginate, table_page},
};
use crate::{
    desktop::required,
    model::{cost_total, iso, now_ns, parse_time, stable_id},
    providers::{Completion, Provider, record_completion},
    resources::string_list,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Instant};
use uuid::Uuid;

const EVALUATORS: &str = "evaluators";
const VERSIONS: &str = "evaluator-versions";
const SETTINGS: &str = "evaluator-settings";
const DEFAULT_MODEL: &str = "default-model";
const RUNS: &str = "evaluation-runs";
pub(super) const INTERNAL_SOURCE: &str = "Evaluator";

fn actor() -> Value {
    json!({"id":"confuse-local","name":"Local","email":null,"image":null})
}

pub(super) async fn request(
    store: &Store,
    project: &str,
    name: &str,
    input: &Value,
) -> Result<Value> {
    match name {
        "evalsV2.list" | "evalsV2.listGallery" | "evalsV2.filterOptions" | "evalsV2.options" => {
            browse(store, project, name, input)
        }
        "evalsV2.get" => details(store, project, required(input, "evaluatorId")?),
        "evalsV2.versions" => versions(store, project, input),
        "evalsV2.create" | "evalsV2.update" => {
            let id = save(store, project, input, name == "evalsV2.update")?;
            details(store, project, &id)
        }
        "evalsV2.delete" | "evalsV2.deleteMany" => delete(store, project, input),
        "evalsV2.test" => test(store, project, input).await,
        "evalsV2.activationCostEstimates" => activation_estimates(store, project, input),
        "evalsV2.executionSummaries" => summaries(store, project, &input["evaluatorIds"]),
        "evalsV2.costByEvaluatorIds" => {
            costs(store, project, &input["evaluatorIds"], "evaluatorId")
        }
        "evalsV2.suggestName" | "evalsV2.suggestDescription" => {
            suggest(store, project, input, name == "evalsV2.suggestName").await
        }
        "defaultLlmModel.fetchDefaultModel" => Ok(store
            .resource(project, SETTINGS, DEFAULT_MODEL)?
            .unwrap_or_default()),
        "defaultLlmModel.upsertDefaultModel" => {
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
        "defaultLlmModel.deleteDefaultModel" => {
            store.delete_resource(project, SETTINGS, DEFAULT_MODEL)?;
            Ok(json!({"success":true}))
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn visible(row: &Value) -> bool {
    row["latestVersion"].is_object() && row["deletedAt"].is_null()
}

pub(super) fn get(store: &Store, project: &str, id: &str) -> Result<Value> {
    store
        .resource(project, EVALUATORS, id)?
        .filter(|row| row["id"] == id && visible(row))
        .ok_or_else(|| fail("NOT_FOUND", "Evaluator not found"))
}

fn hydrated(mut row: Value, rules: &[Value], default: &Value) -> Value {
    let assignments = rules.iter().flat_map(|rule| {
        rule["assignments"].as_array().into_iter().flatten()
            .filter(|assignment| assignment["evaluatorId"] == row["id"]).map(|assignment| json!({
                "id":assignment["id"], "evaluationRuleId":rule["id"],
                "variableMapping":assignment["variableMapping"],
                "evaluationRule":{"id":rule["id"],"name":rule["name"],"status":rule["status"],
                    "targetObject":rule["targetObject"],"filter":rule["filter"],"enabled":rule["enabled"]},
            }))
    }).collect::<Vec<_>>();
    let active = assignments
        .iter()
        .any(|assignment| assignment["evaluationRule"]["status"] == "ACTIVE");
    row["assignedRuleIds"] = json!(
        assignments
            .iter()
            .map(|item| &item["evaluationRuleId"])
            .collect::<Vec<_>>()
    );
    row["hasActiveRules"] = json!(active);
    row["_count"] = json!({"assignments":assignments.len()});
    row["assignments"] = json!(assignments);
    row["status"] = json!(if !row["blockedAt"].is_null() {
        "BLOCKED"
    } else if active {
        "ACTIVE"
    } else {
        "INACTIVE"
    });
    row["createdByUser"] = actor();
    row["creator"] = json!("Local");
    row["versions"] = json!([row["latestVersion"]]);
    row["effectiveModel"] = row["latestVersion"]["model"]
        .as_str()
        .map_or_else(|| default["model"].clone(), |model| json!(model));
    row["model"] = row["effectiveModel"].clone();
    row
}

fn details(store: &Store, project: &str, id: &str) -> Result<Value> {
    let evaluator = get(store, project, id)?;
    let default = store
        .resource(project, SETTINGS, DEFAULT_MODEL)?
        .unwrap_or_default();
    let rules = store.resources(project, "evaluation-rules")?;
    let mut data = hydrated(evaluator, &rules, &default);
    if let Some(rule) = rules.iter().find(|rule| {
        rule["targetObject"] == "event"
            && rule["assignments"]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item["evaluatorId"] == id))
    }) {
        data["sampleFilter"] = rule["filter"].clone();
    }
    Ok(data)
}

fn matching(row: &Value, input: &Value) -> bool {
    let search = input["search"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    row["name"]
        .as_str()
        .is_some_and(|name| name.to_lowercase().contains(&search))
        && includes(row, &input["filter"])
}

fn browse(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let rules = store.resources(project, "evaluation-rules")?;
    let default = store
        .resource(project, SETTINGS, DEFAULT_MODEL)?
        .unwrap_or_default();
    let mut rows = store
        .resources(project, EVALUATORS)?
        .into_iter()
        .filter(visible)
        .map(|row| hydrated(row, &rules, &default))
        .filter(|row| matching(row, input))
        .collect::<Vec<_>>();
    let total = rows.len();
    let limit = limit(input)?;
    match name {
        "evalsV2.options" => {
            rows.sort_by(|a, b| {
                a["name"]
                    .as_str()
                    .cmp(&b["name"].as_str())
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            });
            rows.truncate(limit);
            Ok(json!(rows))
        }
        "evalsV2.filterOptions" => {
            let options = |field: &str| {
                rows.iter()
                    .filter_map(|row| row[field].as_str())
                    .collect::<BTreeSet<_>>()
            };
            Ok(
                json!({"name":options("name"),"creator":options("creator"),"model":options("effectiveModel")}),
            )
        }
        "evalsV2.listGallery" => {
            let key = |row: &Value| {
                (
                    parse_time(&row["createdAt"]).unwrap_or_default(),
                    row["id"].as_str().unwrap_or_default().to_owned(),
                )
            };
            rows.sort_by_key(|row| std::cmp::Reverse(key(row)));
            if input["cursor"].is_object() {
                let cursor = key(&input["cursor"]);
                rows.retain(|row| key(row) < cursor);
            }
            let next = (rows.len() > limit)
                .then(|| json!({"id":rows[limit-1]["id"],"createdAt":rows[limit-1]["createdAt"]}));
            rows.truncate(limit);
            Ok(json!({"evaluators":rows,"totalItems":total,"nextCursor":next}))
        }
        _ => {
            let mut page = table_page(input);
            if page["orderBy"].is_null() {
                page["orderBy"] = json!({"column":"updatedAt","order":"DESC"});
            }
            Ok(json!({"evaluators":paginate(rows,&page)?,"totalItems":total}))
        }
    }
}

fn limit(input: &Value) -> Result<usize> {
    let limit = input["limit"].as_u64().unwrap_or(50);
    if !(1..=500).contains(&limit) {
        bail!("Invalid pagination limit");
    }
    Ok(limit as usize)
}

fn versions(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let id = required(input, "evaluatorId")?;
    get(store, project, id)?;
    let limit = limit(input)?;
    let until = input["cursor"]
        .as_str()
        .map(|cursor| -> Result<_> {
            let token: Value = serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(cursor)
                    .context("Invalid version cursor")?,
            )?;
            token["version"]
                .as_u64()
                .filter(|n| *n > 0 && token["v"] == 1)
                .context("Invalid version cursor")
        })
        .transpose()?
        .unwrap_or(u64::MAX);
    let mut data = store.access(|conn| {
        let mut query = conn.prepare("SELECT data FROM resources
            WHERE project=?1 AND kind=?2 AND json_extract(data,'$.evaluatorId')=?3
            AND json_extract(data,'$.version') < ?4 ORDER BY json_extract(data,'$.version') DESC LIMIT ?5")?;
        query.query_map(params![project, VERSIONS,id, i64::try_from(until).unwrap_or(i64::MAX),limit as i64 + 1], |row| row.get::<_, String>(0))?
            .map(|row| decode::<Value>(&row?)).collect::<Result<Vec<_>>>()
    })?;
    let next = (data.len() > limit).then(|| {
        URL_SAFE_NO_PAD.encode(json!({"v":1,"version":data[limit-1]["version"]}).to_string())
    });
    data.truncate(limit);
    Ok(json!({"data":data,"nextCursor":next}))
}

fn exact(tx: &Transaction<'_>, project: &str, id: &str) -> Result<Option<Value>> {
    let result: Option<String> = tx
        .query_row(
            "SELECT data FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
            params![project, EVALUATORS, id],
            |row| row.get(0),
        )
        .optional()?;
    result.as_deref().map(decode::<Value>).transpose()
}

fn save(store: &Store, project: &str, input: &Value, edit: bool) -> Result<String> {
    let name = required(input, "name")?.trim();
    let description = input["description"].as_str().map(str::trim);
    if name.is_empty()
        || name.chars().count() > 500
        || description.is_some_and(|text| text.chars().count() > 2000)
    {
        bail!("Invalid evaluator name or description");
    }
    let id = input["evaluatorId"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if !edit && Uuid::parse_str(&id).is_err() {
        bail!("Invalid evaluator ID");
    }
    let definition = normalize(&input["definition"])?;
    if let Some(provider) = definition["provider"].as_str() {
        store.provider(project, provider)?;
    }
    store.transaction(|tx| {
        let prev = exact(tx, project, &id)?;
        let old = prev.as_ref().filter(|row| visible(row));
        if edit && old.is_none() {
            return Err(fail("NOT_FOUND", "Evaluator not found"));
        }
        let unchanged = old.is_some_and(|row| row["definition"] == definition);
        if !edit && prev.is_some() {
            if unchanged && old.is_some_and(|row| row["name"] == name && row["description"] == json!(description)) {
                return Ok(id);
            }
            return Err(fail("CONFLICT", "An evaluator with this ID already exists"));
        }
        let version = if unchanged {
            old.context("Missing evaluator")?["latestVersion"].clone()
        } else {
            let next = old.and_then(|row| row["latestVersion"]["version"].as_u64()).unwrap_or(0) + 1;
            let mut version = definition.clone();
            version["evaluatorId"] = json!(id);
            version["version"] = json!(next);
            version["evaluator"] = json!({"type":definition["type"]});
            version["createdByUser"] = actor();
            Store::write_resource(tx, project, VERSIONS, version)?
        };
        Store::write_resource(tx, project, EVALUATORS, json!({"id":id,"name":name,
            "type":definition["type"],"description":description,"definition":definition,"latestVersion":version,
            "isBuiltIn":false,"blockedAt":null,"blockReason":null,"blockMessage":null,
            "createdByUserId":"confuse-local"}))?;
        Ok(id)
    })
}

fn delete(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let rules = store.resources(project, "evaluation-rules")?;
    let ids = if input["isBatchAction"] == true {
        let default = store
            .resource(project, SETTINGS, DEFAULT_MODEL)?
            .unwrap_or_default();
        store
            .resources(project, EVALUATORS)?
            .into_iter()
            .filter(visible)
            .map(|row| hydrated(row, &rules, &default))
            .filter(|row| matching(row, input))
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect()
    } else if let Some(id) = input["evaluatorId"].as_str() {
        vec![id.to_owned()]
    } else {
        let ids = string_list(&input["evaluatorIds"]);
        if ids.is_empty() || ids.len() > 100 {
            bail!("Choose up to 100 evaluators");
        }
        ids
    };
    let ids = ids.iter().map(String::as_str).collect::<BTreeSet<_>>();
    store.transaction(|tx| {
        for id in &ids {
            let exists = exact(tx, project, id)?.is_some_and(|row| visible(&row));
            if !exists {
                return Err(fail("NOT_FOUND", "Evaluator not found"));
            }
            tx.execute(
                "DELETE FROM resources WHERE project=?1 AND
                ((kind=?2 AND id=?3) OR (kind=?4 AND json_extract(data,'$.evaluatorId')=?3))",
                params![project, EVALUATORS, id, VERSIONS],
            )?;
        }
        for mut rule in rules {
            if let Some(assignments) = rule["assignments"].as_array_mut() {
                let before = assignments.len();
                assignments.retain(|item| {
                    item["evaluatorId"]
                        .as_str()
                        .is_none_or(|id| !ids.contains(id))
                });
                if assignments.len() != before {
                    Store::write_resource(tx, project, "evaluation-rules", rule)?;
                }
            }
        }
        Ok(json!({"success":true}))
    })
}

fn references(template: &str) -> impl Iterator<Item = &str> {
    template
        .split("{{")
        .skip(1)
        .filter_map(|piece| piece.split_once("}}").map(|(var, _)| var.trim()))
        .filter(|var| !var.is_empty())
}

fn normalize(input: &Value) -> Result<Value> {
    if input["type"] == "CODE" {
        return code_evaluator::normalize(input);
    }
    if input["type"] != "LLM_AS_JUDGE" {
        bail!("Choose a TypeScript or LLM-as-a-judge evaluator");
    }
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

async fn suggest(store: &Store, project: &str, input: &Value, name: bool) -> Result<Value> {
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

pub(super) async fn evaluate(
    store: &Store,
    project: &str,
    evaluator_id: Option<&str>,
    definition: &Value,
    data: &Value,
    mapping: &Value,
) -> Result<Value> {
    if definition["type"] == "CODE" {
        return code_evaluator::run(store, project, evaluator_id, definition, data).await;
    }
    judge(store, project, evaluator_id, definition, data, mapping).await
}

async fn judge(
    store: &Store,
    project: &str,
    evaluator_id: Option<&str>,
    definition: &Value,
    data: &Value,
    mapping: &Value,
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
    let start = now_ns();
    let (text, usage) = provider
        .complete_messages(project, Some(&model), &messages, &parameters)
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
            source: INTERNAL_SOURCE,
            environment: Some("langfuse-llm-as-a-judge"),
            metadata: json!({"evaluatorId":evaluator_id}),
            model: Some(model.clone()),
            input: json!(messages),
            output: json!(text),
            usage,
            start,
            error: result.as_ref().err().map(ToString::to_string),
            ..Default::default()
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
        }
        Err(error) => {
            response["success"] = json!(false);
            response["error"] = json!(error.to_string());
        }
    }
    Ok(response)
}

async fn test(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let start = Instant::now();
    let definition = normalize(&input["definition"])?;
    let trace = required(input, "traceId")?;
    let id = required(input, "observationId")?;
    let observation = super::tracing::observation(store, project, trace, id)?
        .ok_or_else(|| fail("NOT_FOUND", "Observation not found"))?;
    let trace = store.trace(project, trace)?.context("Trace not found")?;
    let experiment = evaluation_rules::experiment_context(store, project, &trace.id)?;
    let data = evaluation_rules::evaluation_sample(&observation, &trace, project, &experiment);
    let mut result = evaluate(
        store,
        project,
        input["evaluatorId"].as_str(),
        &definition,
        &data,
        &definition["variableMapping"],
    )
    .await
    .unwrap_or_else(|error| json!({"success":false,"error":error.to_string(),"variables":[]}));
    result["durationMs"] = json!(start.elapsed().as_millis() as u64);
    if let (Some(evaluator), Some(execution)) = (
        input["evaluatorId"].as_str(),
        result["executionTraceId"].as_str(),
    ) && (Uuid::parse_str(evaluator).is_ok() || get(store, project, evaluator).is_ok())
    {
        record_run(store, project, evaluator, "test", execution, &result)?;
    }
    Ok(result)
}

pub(super) fn record_run(
    store: &Store,
    project: &str,
    evaluator: &str,
    rule: &str,
    target: &str,
    result: &Value,
) -> Result<Value> {
    store.put_resource(
        project,
        RUNS,
        json!({"id":stable_id(&[rule,evaluator,target],16),"evaluatorId":evaluator,
        "ruleId":rule,"targetId":target,"success":result["success"],"error":result["error"],
        "executionTraceId":result["executionTraceId"],"estimatedCostUsd":result["estimatedCostUsd"],
        "targetTraceId":result["targetTraceId"],"evaluatorVersionId":result["evaluatorVersionId"]}),
    )
}

pub(super) fn has_run(
    store: &Store,
    project: &str,
    evaluator: &str,
    rule: &str,
    target: &str,
) -> Result<bool> {
    Ok(store
        .resource(project, RUNS, &stable_id(&[rule, evaluator, target], 16))?
        .is_some())
}

pub(super) fn costs(store: &Store, project: &str, input: &Value, field: &str) -> Result<Value> {
    let ids = string_list(input);
    if ids.len() > 100 {
        bail!("Choose up to 100 resources");
    }
    let cutoff = now_ns() - 7 * 86_400_000_000_000;
    let runs = store.resources(project, RUNS)?;
    Ok(json!(
        ids.into_iter()
            .filter_map(|id| {
                let total = runs
                    .iter()
                    .filter(|run| {
                        run[field] == id
                            && parse_time(&run["createdAt"]).is_some_and(|at| at >= cutoff)
                    })
                    .filter_map(|run| run["estimatedCostUsd"].as_f64())
                    .reduce(|a, b| a + b);
                total.map(|cost| (id, json!(cost)))
            })
            .collect::<serde_json::Map<_, _>>()
    ))
}

fn activation_estimates(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let ids = string_list(&input["evaluatorIds"]);
    if ids.is_empty() || ids.len() > 100 {
        bail!("Choose up to 100 evaluators");
    }
    let sampling = input["sampling"]
        .as_f64()
        .filter(|rate| (0.0..=1.0).contains(rate))
        .context("Invalid evaluation sampling rate")?;
    let range = &input["timeRange"];
    let from = parse_time(&range["from"]).unwrap_or_else(|| now_ns() - 7 * 86_400_000_000_000);
    let to = parse_time(&range["to"]).unwrap_or_else(now_ns);
    if from > to {
        bail!("Invalid evaluation date range");
    }
    let mut filters = input["filter"].as_array().cloned().unwrap_or_default();
    filters.extend([
        json!({"column":"startTime","type":"datetime","operator":">=","value":iso(from)}),
        json!({"column":"startTime","type":"datetime","operator":"<=","value":iso(to)}),
        json!({"column":"source","type":"stringOptions","operator":"none of","value":[INTERNAL_SOURCE]}),
    ]);
    let matching = super::tracing::event_rows(store, project, &json!({"filter":filters}))?.len();
    let runs = store.resources(project, RUNS)?;
    let mut results = Vec::with_capacity(ids.len());
    for (index, id) in ids.iter().enumerate() {
        let evaluator = get(store, project, id)?;
        let test_cost = if evaluator["type"] == "CODE" {
            Some(0.0)
        } else {
            runs.iter()
                .filter(|run| run["evaluatorId"] == *id)
                .find_map(|run| run["estimatedCostUsd"].as_f64())
                .or_else(|| {
                    (index == 0)
                        .then(|| input["knownTestRunCostUsd"].as_f64())
                        .flatten()
                })
        };
        results.push(json!({"evaluatorId":id,"matchingObservations":matching,"sampling":sampling,
            "testRunCostUsd":test_cost,"estimatedCostUsd":test_cost.map(|cost|cost * matching as f64 * sampling)}));
    }
    Ok(json!(results))
}

fn summaries(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let ids = string_list(input);
    if ids.is_empty() || ids.len() > 100 {
        bail!("Choose up to 100 evaluators");
    }
    let runs = store.resources(project, RUNS)?;
    Ok(json!(
        ids.into_iter()
            .map(|id| {
                let rows = runs.iter().filter(|run| run["evaluatorId"] == id);
                let (total, failed) = rows.fold((0, 0), |(total, failed), run| {
                    (total + 1, failed + usize::from(run["success"] == false))
                });
                (id, json!({"total":total,"failed":failed}))
            })
            .collect::<serde_json::Map<_, _>>()
    ))
}
