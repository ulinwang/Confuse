use crate::shared::query::paginate;
use crate::{
    model::{Observation, iso},
    resources::string_list,
    shared::{fail, required},
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::{Context, Result, bail};
use regex::{Regex, RegexBuilder};
use rusqlite::params;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};
use uuid::Uuid;

const PROJECT_MODELS: &str = "models";
const ORG_MODELS: &str = "organization-models";

// MIT-licensed default prices from the Langfuse revision pinned by desktop/next/source.mjs.
static DEFAULT_MODELS: LazyLock<Vec<(Value, Option<Regex>)>> = LazyLock::new(|| {
    let data: Vec<Value> = serde_json::from_str(include_str!("default-model-prices.json"))
        .expect("pinned model prices are valid JSON");
    data.into_iter()
        .map(|mut model| {
            model["scope"] = json!("LANGFUSE");
            model["projectId"] = Value::Null;
            let matcher = model["matchPattern"]
                .as_str()
                .and_then(|pattern| compile(pattern, true).ok());
            (model, matcher)
        })
        .collect()
});

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let (namespace, operation) = name.split_once('.').context("Invalid Model procedure")?;
    let scope = (namespace == "models").then_some(project);
    let (owner, kind, label) = scope
        .map_or((DEFAULT_PROJECT, ORG_MODELS, "ORGANIZATION"), |project| {
            (project, PROJECT_MODELS, "PROJECT")
        });
    match operation {
        "getById" => {
            let id = required(input, "modelId")?;
            visible(store, scope)?
                .into_iter()
                .find(|row| row["id"] == id)
                .ok_or_else(|| fail("NOT_FOUND", "Model not found"))
        }
        "getAll" => {
            let mut rows = visible(store, scope)?;
            rows.sort_by(|a, b| {
                rank(&a["scope"])
                    .cmp(&rank(&b["scope"]))
                    .then_with(|| a["modelName"].as_str().cmp(&b["modelName"].as_str()))
                    .then_with(|| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()))
            });
            let search = input["searchString"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let mut seen = BTreeMap::<String, usize>::new();
            let mut duplicates = BTreeSet::new();
            let data = rows
                .into_iter()
                .filter_map(|mut model| {
                    let name = model["modelName"].as_str()?;
                    if !name.to_lowercase().contains(&search) {
                        return None;
                    }
                    let rank = rank(&model["scope"]);
                    if !duplicates.insert((rank, name.to_owned())) {
                        return None;
                    }
                    let first = seen.entry(name.to_owned()).or_insert(rank);
                    model["isOverridden"] = json!(*first < rank);
                    Some(model)
                })
                .collect::<Vec<_>>();
            let count = data.len();
            Ok(json!({"models":paginate(data,input)?,"totalCount":count}))
        }
        "upsert" => save(store, owner, kind, label, input),
        "delete" => {
            let id = required(input, "modelId")?;
            let row = owned(store, owner, kind, id)?;
            store.access(|conn| {
                conn.execute(
                    "DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
                    params![owner, kind, id],
                )?;
                Ok(row)
            })
        }
        "testMatch" => {
            let model = required(input, "modelName")?;
            let selection = parsed_model(store, scope, model)?;
            if let Some(model) = selection
                && let Some(tier) = select_tier(
                    &model,
                    &input["usageDetails"],
                    &input["modelParameters"],
                    &input["metadata"],
                )
            {
                return Ok(json!({"matched":true,"model":{
                    "id":model["id"],"modelName":model["modelName"],"matchPattern":model["matchPattern"],
                    "scope":model["scope"],"projectId":model["projectId"],
                },"matchedTier":tier}));
            }
            Ok(json!({"matched":false}))
        }
        "lastUsedByModelIds" => {
            let ids = string_list(&input["modelIds"]);
            if ids.len() > 500 {
                bail!("Too many model identifiers");
            }
            let ids = ids.iter().map(String::as_str).collect::<BTreeSet<_>>();
            let (rows, _) = store.observations(project, None, None, i64::MAX as usize, 0)?;
            let mut usage = Map::new();
            for row in rows {
                if let Some(id) = row.metadata["pricingModelId"].as_str()
                    && ids.contains(id)
                {
                    usage.insert(id.to_owned(), json!(iso(row.start_ns)));
                }
            }
            Ok(Value::Object(usage))
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn rank(value: &Value) -> usize {
    match value.as_str() {
        Some("PROJECT") => 0,
        Some("ORGANIZATION") => 1,
        _ => 2,
    }
}

fn local_models(store: &Store, project: Option<&str>) -> Result<Vec<Value>> {
    let mut rows = if let Some(project) = project {
        store.resources(project, PROJECT_MODELS)?
    } else {
        Vec::new()
    };
    rows.extend(
        store
            .resources(DEFAULT_PROJECT, ORG_MODELS)?
            .into_iter()
            .map(|mut row| {
                row["projectId"] = Value::Null;
                row
            }),
    );
    Ok(rows)
}

fn visible(store: &Store, project: Option<&str>) -> Result<Vec<Value>> {
    let mut rows = local_models(store, project)?;
    rows.extend(DEFAULT_MODELS.iter().map(|(row, _)| row.clone()));
    Ok(rows)
}

fn owned(store: &Store, owner: &str, kind: &str, id: &str) -> Result<Value> {
    store
        .resource(owner, kind, id)?
        .filter(|row| row["id"] == id)
        .ok_or_else(|| fail("NOT_FOUND", "Editable model not found"))
}

fn save(store: &Store, owner: &str, kind: &str, scope: &str, input: &Value) -> Result<Value> {
    let name = required(input, "modelName")?.trim();
    let pattern = required(input, "matchPattern")?;
    if name.is_empty() || name.chars().count() > 500 {
        bail!("Invalid model name");
    }
    compile(pattern, true)?;
    let id = input["modelId"].as_str();
    if let Some(id) = id {
        owned(store, owner, kind, id)?;
    }
    let tiers = input["pricingTiers"]
        .as_array()
        .filter(|tiers| !tiers.is_empty() && tiers.len() <= 100)
        .context("Add at least one price tier")?;
    let mut names = BTreeSet::new();
    let mut priorities = BTreeSet::new();
    let mut output = Vec::new();
    let mut defaults = 0;
    for tier in tiers {
        let priority = tier["priority"]
            .as_u64()
            .filter(|number| *number <= 999)
            .context("Invalid pricing tier priority")?;
        let tier_name = required(tier, "name")?.trim();
        let is_default = tier["isDefault"] == true;
        let conditions = tier["conditions"]
            .as_array()
            .filter(|conditions| conditions.len() <= 100)
            .context("Invalid pricing tier conditions")?;
        if tier_name.is_empty()
            || !names.insert(tier_name)
            || !priorities.insert(priority)
            || (is_default != conditions.is_empty())
            || (is_default != (priority == 0))
        {
            bail!("Pricing tiers require unique priorities and names, with a default tier at zero");
        }
        defaults += usize::from(is_default);
        for condition in conditions {
            if condition["source"].is_null() {
                compile(
                    required(condition, "usageDetailPattern")?,
                    condition["caseSensitive"] == true,
                )?;
                if !matches!(
                    condition["operator"].as_str(),
                    Some("gt" | "gte" | "lt" | "lte" | "eq" | "neq")
                ) || condition["value"].as_f64().is_none_or(|value| value < 0.)
                {
                    bail!("Invalid pricing usage comparison");
                }
            } else if !matches!(
                condition["source"].as_str(),
                Some("metadata" | "model_parameters")
            ) || condition["key"].as_str().is_none_or(str::is_empty)
                || condition["operator"] != "in"
                || string_list(&condition["values"]).is_empty()
            {
                bail!("Invalid pricing attribute condition");
            }
        }
        let prices = tier["prices"]
            .as_object()
            .filter(|prices| prices.len() <= 500)
            .context("Invalid usage prices")?;
        if prices.iter().any(|(key, value)| {
            key.trim().is_empty() || value.as_f64().is_none_or(|price| price < 0.)
        }) {
            bail!("Prices must be nonnegative numbers");
        }
        output.push(json!({"id":Uuid::new_v4().to_string(),"name":tier_name,"priority":priority,"isDefault":is_default,"conditions":conditions,"prices":prices}));
    }
    if defaults != 1 {
        bail!("Set one default price tier");
    }
    output.sort_by_key(|tier| tier["priority"].as_u64().unwrap_or_default());
    store.transaction(|tx| {
        let same_name = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND name=?3
            AND (?4 IS NULL OR id<>?4))",
            params![owner, kind, name, id],
            |row| row.get::<_, bool>(0),
        )?;
        if same_name {
            return Err(fail("CONFLICT", "A model with this name already exists"));
        }
        let mut row = Store::write_resource(
            tx,
            owner,
            kind,
            json!({
                "id":id,"scope":scope,"name":name,"modelName":name,"matchPattern":pattern,
                "tokenizerId":input["tokenizerId"].as_str().filter(|id| *id!="None"),
                "tokenizerConfig":input["tokenizerConfig"],"pricingTiers":output,
            }),
        )?;
        if kind == ORG_MODELS {
            row["projectId"] = Value::Null;
        }
        Ok(row)
    })
}

fn compile(pattern: &str, case_sensitive: bool) -> Result<Regex> {
    if pattern.is_empty() || pattern.len() > 2_000 {
        bail!("Invalid model match pattern length");
    }
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(256 * 1024)
        .build()
        .context("Invalid model match pattern")
}

pub(crate) fn parsed_model(
    store: &Store,
    project: Option<&str>,
    model: &str,
) -> Result<Option<Value>> {
    for row in local_models(store, project)? {
        let matches = row["matchPattern"]
            .as_str()
            .and_then(|pattern| compile(pattern, true).ok())
            .is_some_and(|matcher| matcher.is_match(model));
        if matches {
            return Ok(Some(row));
        }
    }
    Ok(DEFAULT_MODELS
        .iter()
        .find(|(_, pattern)| {
            pattern
                .as_ref()
                .is_some_and(|matcher| matcher.is_match(model))
        })
        .map(|(row, _)| row.clone()))
}

fn select_tier<'a>(
    model: &'a Value,
    usage: &Value,
    parameters: &Value,
    metadata: &Value,
) -> Option<&'a Value> {
    let tiers = model["pricingTiers"].as_array()?;
    let matching = tiers
        .iter()
        .filter(|tier| {
            tier["isDefault"] != true
                && usage.as_object().is_some_and(|usage| !usage.is_empty())
                && tier["conditions"].as_array().is_some_and(|list| {
                    !list.is_empty()
                        && list.iter().all(|condition| {
                            matches_condition(condition, usage, parameters, metadata)
                        })
                })
        })
        .min_by_key(|tier| tier["priority"].as_u64().unwrap_or_default());
    matching.or_else(|| tiers.iter().find(|tier| tier["isDefault"] == true))
}

fn input_cache_detail(name: &str) -> bool {
    matches!(name, "input_cached" | "input_cache_write")
}

fn matches_condition(
    condition: &Value,
    usage: &Value,
    parameters: &Value,
    metadata: &Value,
) -> bool {
    if let Some(source) = condition["source"].as_str() {
        let attrs = if source == "metadata" {
            metadata
        } else {
            parameters
        };
        let key = condition["key"].as_str().unwrap_or_default();
        let value = attrs
            .get(key)
            .filter(|value| value.is_boolean() || value.is_number() || value.is_string())
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string())
            });
        return value.is_some_and(|value| string_list(&condition["values"]).contains(&value));
    }
    let pattern = condition["usageDetailPattern"].as_str().unwrap_or_default();
    let Ok(pattern) = compile(pattern, condition["caseSensitive"] == true) else {
        return false;
    };
    // Normalized input includes cache reads and writes. Keep the details
    // available to rules that match just cache usage, or lack an input total.
    let includes_input = usage["input"].is_number() && pattern.is_match("input");
    let count = usage
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !includes_input || !input_cache_detail(key))
        .filter(|(key, _)| pattern.is_match(key))
        .filter_map(|(_, amount)| amount.as_f64())
        .sum::<f64>();
    let Some(amount) = condition["value"].as_f64() else {
        return false;
    };
    match condition["operator"].as_str() {
        Some("gt") => count > amount,
        Some("gte") => count >= amount,
        Some("lt") => count < amount,
        Some("lte") => count <= amount,
        Some("eq") => count == amount,
        Some("neq") => count != amount,
        _ => false,
    }
}

pub(crate) fn apply(store: &Store, project: &str, observation: &mut Observation) -> Result<()> {
    let Some(name) = observation.model.as_deref() else {
        return Ok(());
    };
    let Some(model) = parsed_model(store, Some(project), name)? else {
        return Ok(());
    };
    let Some(tier) = select_tier(
        &model,
        &observation.usage,
        &observation.model_parameters,
        &observation.metadata,
    ) else {
        return Ok(());
    };
    if observation.cost.is_null() || observation.cost.as_object().is_some_and(Map::is_empty) {
        observation.cost = priced_usage(&observation.usage, &tier["prices"]);
    }
    if observation.metadata.is_null() {
        observation.metadata = json!({});
    }
    if let Some(meta) = observation.metadata.as_object_mut() {
        meta.insert("pricingModelId".to_owned(), model["id"].clone());
        meta.insert("pricingModelName".to_owned(), model["modelName"].clone());
        meta.insert("pricingTierId".to_owned(), tier["id"].clone());
        meta.insert("pricingTierName".to_owned(), tier["name"].clone());
    }
    Ok(())
}

pub(crate) fn estimate_cost(model: &Value, usage: &Value) -> Option<f64> {
    let tier = select_tier(model, usage, &Value::Null, &Value::Null)?;
    priced_usage(usage, &tier["prices"])["total"].as_f64()
}

fn priced_usage(usage: &Value, prices: &Value) -> Value {
    let mut cost = Map::new();
    let mut input = usage["input"].as_f64().unwrap_or_default().max(0.);
    // Cached units are part of input. Deduct them once, and only if the
    // selected tier has a separate rate (including an explicit zero rate).
    for (field, aliases) in [
        (
            "input_cached",
            &[
                "input_cached_tokens",
                "input_cache_read",
                "cache_read_input_tokens",
            ][..],
        ),
        (
            "input_cache_write",
            &[
                "input_cache_write_tokens",
                "input_cache_creation",
                "cache_write_tokens",
            ][..],
        ),
    ] {
        if let Some(units) = usage[field].as_f64().filter(|n| *n > 0. && *n <= input)
            && let Some(price) = prices[field]
                .as_f64()
                .or_else(|| aliases.iter().find_map(|name| prices[*name].as_f64()))
            && (units * price).is_finite()
        {
            cost.insert(field.to_owned(), json!(units * price));
            input -= units;
        }
    }
    for (name, value) in usage.as_object().into_iter().flatten() {
        if input_cache_detail(name) {
            continue;
        }
        if let (Some(mut units), Some(price)) =
            (value.as_f64().filter(|n| *n >= 0.), prices[name].as_f64())
        {
            if name == "input" {
                units = input;
            }
            if (units * price).is_finite() {
                cost.insert(name.clone(), json!(units * price));
            }
        }
    }
    if !cost.is_empty() && !cost.contains_key("total") {
        cost.insert(
            "total".to_owned(),
            json!(cost.values().filter_map(Value::as_f64).sum::<f64>()),
        );
    }
    Value::Object(cost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::metrics;

    #[test]
    fn cache_hits_and_writes_count_once_at_the_context_boundary() -> Result<()> {
        let store = Store::memory()?;
        for (uncached, writes, tier, cost) in [
            (10_000, 0, "Standard", 0.0015),
            (10_000, 40_000, "Standard", 0.0065),
            (10_001, 40_000, "Large Context (>100K)", 0.0325005),
        ] {
            let mut observation = Observation {
                model: Some("claude-haiku-5-5".into()),
                usage: metrics(&json!({
                    "input_tokens":uncached, "cache_read_input_tokens":50_000,
                    "cache_creation_input_tokens":writes
                })),
                ..Default::default()
            };
            apply(&store, DEFAULT_PROJECT, &mut observation)?;
            assert_eq!(observation.metadata["pricingTierName"], tier);
            assert!((observation.cost["total"].as_f64().unwrap() - cost).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn cache_counters_still_match_independent_tier_conditions() {
        let matches = |usage: &Value, pattern: &str, count: i64| {
            matches_condition(
                &json!({"usageDetailPattern":pattern, "operator":"eq", "value":count}),
                usage,
                &Value::Null,
                &Value::Null,
            )
        };
        let usage = metrics(&json!({"prompt_tokens":60_000,"prompt_cache_hit_tokens":50_000}));
        assert!(matches(&usage, "input", 60_000));
        assert!(matches(&usage, "cached", 50_000));
        let usage = json!({"input_cached":30,"input_cache_write":20});
        assert!(matches(&usage, "input", 50));
    }

    #[test]
    fn cache_prices_do_not_double_count_inclusive_input() {
        let prices = json!({"input":2,"output":4,"input_cached_tokens":1,"input_cache_read":1});
        for payload in [
            json!({"prompt_tokens":307, "completion_tokens":38, "prompt_cache_hit_tokens":128,
                "prompt_tokens_details":{"cached_tokens":128}}),
            json!({"prompt_tokens":307, "completion_tokens":38, "prompt_tokens_details":{"cached_tokens":128}}),
            json!({"input_tokens":307, "output_tokens":38, "input_tokens_details":{"cached_tokens":128}}),
            json!({"input_tokens":179, "output_tokens":38, "cache_read_input_tokens":128}),
        ] {
            let usage = metrics(&payload);
            assert_eq!(usage["input"], 307);
            assert_eq!(usage["input_cached"], 128);
            assert_eq!(
                priced_usage(&usage, &prices),
                json!({"input":358.,"input_cached":128.,"output":152.,"total":638.})
            );
            assert_eq!(
                priced_usage(&usage, &json!({"input":2,"output":4}))["total"],
                766.
            );
            assert_eq!(
                priced_usage(&usage, &json!({"input":2,"input_cached":0}))["total"],
                358.
            );
        }
        let usage = metrics(
            &json!({"input_tokens":10, "cache_read_input_tokens":3, "cache_creation_input_tokens":2}),
        );
        assert_eq!(usage["input"], 15);
        assert_eq!(
            priced_usage(
                &usage,
                &json!({"input":2,"input_cache_creation":5,"input_cache_read":1})
            )["total"],
            33.
        );
        let invalid = metrics(&json!({"prompt_tokens":7,"prompt_cache_hit_tokens":100}));
        assert_eq!(priced_usage(&invalid, &prices)["total"], 14.);
    }
}
