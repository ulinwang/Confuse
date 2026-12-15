use super::{
    MAPS,
    queries::{get_map, rule, stored_map_models},
};
use crate::{
    model::{iso, now_ns, parse_time, stable_id},
    providers::Provider,
    resources::string_list,
    shared::{fail, required},
    store::Store,
    topics,
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SLOTS: [(&str, &str, &str); 3] = [
    ("summary", "summaryProvider", "summaryModel"),
    ("embedding", "embeddingProvider", "embeddingModel"),
    ("clustering", "namingProvider", "namingModel"),
];

pub(super) async fn request(
    store: &Store,
    project: &str,
    name: &str,
    input: &Value,
) -> Result<Value> {
    match name {
        "topics.saveFacet" => save_facet(store, project, input),
        "topics.saveSetup" => save_setup(store, project, input),
        "topics.testModelSettings" => test_models(store, project, input).await,
        "topics.saveRule" => {
            let settings = config(store, project)?;
            Ok(rule(&save_rule(store, project, input, &settings)?))
        }
        "topics.startAnalysis" => start_analysis(store, project, input),
        "topics.setAutomaticProcessing" => set_processing(store, project, input),
        "topics.startCostEstimate" | "topics.costEstimate" => {
            cost_estimate(store, project, name, input)
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn config_key(project: &str) -> String {
    format!("topic-settings:{project}")
}

fn load(store: &Store, project: &str) -> Result<Option<Value>> {
    let text: Option<String> = store.access(|conn| {
        Ok(conn
            .query_row(
                "SELECT value FROM settings WHERE key=?1",
                [config_key(project)],
                |row| row.get(0),
            )
            .optional()?)
    })?;
    text.map(|text| serde_json::from_str(&text).map_err(Into::into))
        .transpose()
}

fn persist(store: &Store, project: &str, settings: &Value) -> Result<()> {
    store.access(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
            params![config_key(project), settings.to_string()],
        )?;
        Ok(())
    })
}

pub(super) fn config(store: &Store, project: &str) -> Result<Value> {
    let Some(settings) = load(store, project)? else {
        return stored_map_models(store, project);
    };
    Ok(settings)
}

pub(crate) fn processing_enabled(store: &Store, project: &str) -> Result<bool> {
    Ok(load(store, project)?.is_none_or(|settings| settings["enabled"] != false))
}

fn model_slot(store: &Store, project: &str, value: &Value) -> Result<Provider> {
    let name = required(value, "provider")?;
    store.provider(project, name)
}

pub(super) fn map_models(store: &Store, project: &str, settings: &Value) -> Result<Value> {
    let dimensions = settings["embeddingDimensions"].as_u64().unwrap_or(1024);
    if !(64..=2048).contains(&dimensions) {
        bail!("Choose 64 to 2048 embedding dimensions");
    }
    let mut map = json!({"dimensions":dimensions,
        "readinessSeconds":settings["traceIdleMs"].as_u64().unwrap_or(300_000)/1_000});
    for (slot, provider_key, model_key) in SLOTS {
        let value = &settings[slot];
        if value.is_null() {
            bail!("Choose a model for {slot}");
        }
        let provider = model_slot(store, project, value)?;
        if slot == "embedding" && provider.format != "openai" {
            bail!("Choose an OpenAI-compatible embeddings connection");
        }
        map[provider_key] = json!(provider.id);
        map[model_key] = json!(required(value, "model")?);
    }
    Ok(map)
}

async fn test_models(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let dimensions = input["embeddingDimensions"].as_u64().unwrap_or(1024);
    if !(64..=2048).contains(&dimensions) {
        bail!("Choose 64 to 2048 embedding dimensions");
    }
    let check = |slot: &'static str| async move {
        let value = &input[slot];
        if value.is_null() {
            return Ok(());
        }
        let model = required(value, "model")?;
        let mut provider = model_slot(store, project, value)?;
        if slot == "embedding" {
            provider.embedding_model = model.to_owned();
            provider
                .embed(project, "Confuse connection check", dimensions as usize)
                .await?;
        } else {
            provider
                .complete(project, Some(model), "Reply with OK.")
                .await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let (summary, embedding, clustering) =
        tokio::join!(check("summary"), check("embedding"), check("clustering"));
    Ok(json!(
        [
            ("summary", summary),
            ("embedding", embedding),
            ("clustering", clustering)
        ]
        .into_iter()
        .filter_map(|(slot, result)| result.err().map(|error| (slot, error.to_string())))
        .collect::<BTreeMap<_, _>>()
    ))
}

fn save_setup(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let current = config(store, project)?;
    let mut settings = current.clone();
    let idle = input["traceIdleMs"]
        .as_u64()
        .context("Trace idle time is required")?;
    if !(60_000..=3_600_000).contains(&idle) || idle % 1_000 != 0 {
        bail!("Choose a whole-second idle time between 1 and 60 minutes");
    }
    let dimensions = input["embeddingDimensions"]
        .as_u64()
        .context("Embedding dimensions are required")?;
    if !(64..=2048).contains(&dimensions) {
        bail!("Choose 64 to 2048 embedding dimensions");
    }
    settings["traceIdleMs"] = json!(idle);
    settings["embeddingDimensions"] = json!(dimensions);
    if !settings["enabled"].is_boolean() {
        settings["enabled"] = json!(false);
    }
    for (slot, _, _) in SLOTS {
        if settings["enabled"] == true && input[slot].is_null() {
            bail!("Choose all models while automatic processing is enabled");
        }
        if !input[slot].is_null() {
            model_slot(store, project, &input[slot])?;
            let _ = required(&input[slot], "model")?;
        }
        settings[slot] = input[slot].clone();
    }
    let saved = if let Some(selected) = input["facets"].as_array() {
        let definitions = topics::facet_versions(store, project)?;
        let mut ids = string_list(&input["customFacetIds"]);
        for choice in selected.iter().filter(|choice| choice["enabled"] == true) {
            let name = required(choice, "name")?;
            let item = definitions
                .iter()
                .find(|facet| facet["isBuiltIn"] == true && facet["name"] == name)
                .context("Unknown built-in Topics facet")?;
            ids.push(required(item, "id")?.to_owned());
        }
        ids.sort();
        ids.dedup();
        let existing = input["ruleId"]
            .as_str()
            .map(|id| get_map(store, project, id))
            .transpose()?;
        let mut fields = json!({"name":input["name"].as_str().or_else(||existing.as_ref()?.get("name")?.as_str()).unwrap_or("Default"),
            "facetIds":ids,"id":input["ruleId"]});
        fields["filter"] = input
            .get("filter")
            .cloned()
            .or_else(|| existing.as_ref().map(|map| map["filters"].clone()))
            .unwrap_or(json!([]));
        rule(&save_rule(store, project, &fields, &settings)?)
    } else {
        if input["ruleId"].is_string() {
            bail!("Choose the facets for the Topics rule");
        }
        Value::Null
    };
    persist(store, project, &settings)?;
    Ok(saved)
}

fn save_facet(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let name = required(input, "name")?.trim();
    let prompt = required(input, "prompt")?.trim();
    let description = input["description"].as_str().unwrap_or_default();
    if name.len() > 100 || !(10..=4_000).contains(&prompt.len()) || description.len() > 500 {
        bail!("Invalid topic facet name, description or prompt");
    }
    let existing = input["facetId"].as_str();
    let saved = topics::facet_versions(store, project)?;
    if saved
        .iter()
        .any(|facet| facet["name"] == name && facet["id"].as_str() != existing)
    {
        return Err(fail("CONFLICT", "A facet with this name already exists"));
    }
    let id = existing
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let previous = saved.iter().find(|facet| facet["id"] == id);
    if existing.is_some() && previous.is_none() {
        return Err(fail("NOT_FOUND", "Facet not found"));
    }
    let mut versions = previous
        .and_then(|facet| facet["versions"].as_array().cloned())
        .unwrap_or_default();
    let version = versions
        .first()
        .and_then(|version| version["version"].as_u64())
        .unwrap_or(0)
        + 1;
    versions.insert(0,json!({"projectId":project,"facetId":id,"version":version,"prompt":prompt,"createdAt":iso(now_ns())}));
    store.put_resource(
        project,
        "topic-facets",
        json!({"id":id,"name":name,"description":description,
        "isBuiltIn":previous.is_some_and(|facet|facet["isBuiltIn"] == true),"versions":versions}),
    )
}

fn save_rule(store: &Store, project: &str, input: &Value, settings: &Value) -> Result<Value> {
    let mut map = map_models(store, project, settings)?;
    let existing = input["id"]
        .as_str()
        .map(|id| get_map(store, project, id))
        .transpose()?;
    if existing.as_ref().is_some_and(|map| map["mode"] != "live") {
        bail!("Choose a live map");
    }
    if existing.is_none()
        && store
            .resources(project, MAPS)?
            .iter()
            .filter(|map| map["mode"] == "live")
            .count()
            >= 5
    {
        bail!("This project already has five live maps");
    }
    map["id"] = input["id"].clone();
    map["mode"] = json!("live");
    map["name"] = json!(required(input, "name")?);
    map["facetIds"] = input["facetIds"].clone();
    map["filters"] = valid_filters(&input["filter"])?;
    map["sample"] = json!(
        sample(input, "sampling")?
            .or_else(|| existing.as_ref()?.get("sample")?.as_u64())
            .unwrap_or(100)
    );
    let mut saved = topics::save(store, project, map)?;
    if existing.as_ref().is_some_and(|map| map["enabled"] == false) {
        saved = topics::change(store, project, required(&saved, "id")?, "pause")?;
    }
    Ok(saved)
}

fn valid_filters(value: &Value) -> Result<Value> {
    if value.is_null() {
        return Ok(json!([]));
    }
    let filters = value
        .as_array()
        .filter(|filters| filters.len() <= 100)
        .context("Use at most 100 filters")?;
    if filters
        .iter()
        .any(|filter| filter["type"] == "positionInTrace")
    {
        bail!("Position filters are unavailable for Topics");
    }
    Ok(value.clone())
}

fn sample(input: &Value, field: &str) -> Result<Option<u64>> {
    if input[field].is_null() {
        return Ok(None);
    }
    let rate = input[field].as_f64().context("Sampling must be a number")?;
    if !(0.01..=1.0).contains(&rate) {
        bail!("Choose a sampling rate from 1 to 100 percent");
    }
    Ok(Some((rate * 100.).round() as u64))
}

fn set_processing(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let enabled = input["enabled"].as_bool().context("Enabled is required")?;
    let mut config = config(store, project)?;
    if enabled {
        map_models(store, project, &config)?;
    }
    let sampling = sample(input, "sampling")?;
    if let (Some(id), Some(rate)) = (input["ruleId"].as_str(), sampling) {
        let map = get_map(store, project, id)?;
        if map["mode"] != "live" {
            bail!("Select a live map");
        }
        store.put_resource(project, MAPS, json!({"id":id,"sample":rate}))?;
    }
    config["enabled"] = json!(enabled);
    persist(store, project, &config)?;
    Ok(json!({"enabled":enabled,"sampling":sampling.map(|rate|rate as f64/100.)}))
}

fn start_analysis(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let config = config(store, project)?;
    let mut map = map_models(store, project, &config)?;
    let range = &input["timeRange"];
    let from = parse_time(&range["from"]).context("Choose a snapshot start time")?;
    let to = parse_time(&range["to"]).context("Choose a snapshot end time")?;
    if from >= to || to.saturating_sub(from) > 30 * 86_400_000_000_000 {
        bail!("Choose a snapshot interval of up to 30 days");
    }
    map["mode"] = json!("snapshot");
    map["name"] = json!(required(input, "label")?);
    map["fromTimestamp"] = json!(iso(from));
    map["toTimestamp"] = json!(iso(to));
    map["filters"] = valid_filters(&input["filter"])?;
    let facets = input["facets"]
        .as_array()
        .context("Choose snapshot facets")?;
    let definitions = topics::facet_versions(store, project)?;
    for facet in facets {
        let id = required(facet, "facetId")?;
        if !definitions
            .iter()
            .any(|item| item["id"] == id && item["versions"][0]["version"] == facet["version"])
        {
            bail!("Choose the active version of each facet");
        }
    }
    map["facetIds"] = json!(
        facets
            .iter()
            .map(|facet| &facet["facetId"])
            .collect::<Vec<_>>()
    );
    map["reuseSummariesOnly"] = json!(input["summarize"].is_null());
    if !input["summarize"].is_null() {
        let limit = input["summarize"]["limit"]
            .as_u64()
            .filter(|limit| (1..=20_000).contains(limit))
            .context("Invalid snapshot summary limit")?;
        map["summaryLimit"] = json!(limit);
    }
    let saved = topics::save(store, project, map)?;
    Ok(json!({"id":saved["id"],"status":"queued"}))
}

fn cost_estimate(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let mut config = config(store, project)?;
    for (slot, _, _) in SLOTS {
        if let Some(value) = input.get(slot) {
            config[slot] = value.clone();
        }
    }
    if config["summary"].is_null() {
        return Ok(Value::Null);
    }
    let ids = string_list(&input["facetIds"]);
    let facets = topics::facet_versions(store, project)?
        .into_iter()
        .filter(|row| ids.iter().any(|id| row["id"] == id.as_str()))
        .map(|row| json!({"facetId":row["id"],"version":row["versions"][0]["version"]}))
        .collect::<Vec<_>>();
    let key = stable_id(
        &[
            "ready-sample-7d-v2",
            &input.to_string(),
            &config.to_string(),
            &serde_json::to_string(&facets)?,
        ],
        16,
    );
    if name == "topics.costEstimate" {
        let Some(mut record) = store.resource(project, "topic-cost-estimates", &key)? else {
            return Ok(Value::Null);
        };
        // A newly configured model price should apply to the saved sample immediately.
        let map = map_models(store, project, &config)?;
        let requests: super::selection::RequestCounts = serde_json::from_value(
            record
                .as_object_mut()
                .and_then(|row| row.remove("requestCounts"))
                .context("Missing Topics request counts")?,
        )?;
        let mut prices = requests.prices(store, project, &map)?;
        record["tokens"] = requests.tokens();
        let sampled = record["sampled"].as_u64().unwrap_or_default();
        prices["perTraceUsd"] = json!(
            prices["estimatedUsd"]
                .as_f64()
                .filter(|_| sampled > 0)
                .map(|cost| cost / sampled as f64)
        );
        record["prices"] = prices;
        return Ok(record);
    }
    let mut map = map_models(store, project, &config)?;
    map["facetIds"] = input["facetIds"].clone();
    map["filters"] = valid_filters(&input["filter"])?;
    let now = now_ns();
    let estimate = super::selection::estimate_usage(store, project, &map, now, true)?;
    let sampled = estimate.sampled;
    let count = estimate.eligible;
    store.put_resource(project,"topic-cost-estimates",json!({
        "id":key,"key":key,"runId":key,"status":"done",
        "startedAt":now/1_000_000,"finishedAt":now_ns()/1_000_000,"error":null,
        "inputs":{"filter":map["filters"],"summaryModel":config["summary"]["model"],"embeddingModel":config["embedding"]["model"],
            "facets":facets},
        "includesNaming":false,"sampled":sampled,"summarizable":count,"skipped":{"tooLarge":0,"noContent":sampled-count},
        "requestCounts":estimate.requests,
    }))?;
    Ok(json!({"key":key}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Observation, Record, Trace},
        store::DEFAULT_PROJECT,
    };

    #[test]
    fn forecast_and_map_price_each_request_before_aggregating() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        store.configure_provider(project, json!({
            "name":"local","model":"default","format":"openai","baseUrl":"http://127.0.0.1:12345/v1"
        }))?;
        let input = json!({
            "facetIds":["outcome"],
            "summary":{"provider":"local","model":"tiered"},
            "embedding":{"provider":"local","model":"unused"},
            "clustering":{"provider":"local","model":"default"}
        });
        let now = now_ns();
        let at = now - 600 * super::super::NANOS;
        let mut sizes = Vec::new();
        for i in 0..10 {
            let id = i.to_string();
            let trace = Trace {
                id: id.clone(),
                start_ns: at,
                received_ns: at,
                ..Default::default()
            };
            store.ingest(
                project,
                &[Record {
                    trace: trace.clone(),
                    root: true,
                    observation: Some(Observation {
                        id: id.clone(),
                        trace_id: id,
                        kind: "GENERATION".into(),
                        input: json!("x".repeat(if i % 2 == 0 { 278 } else { 5078 })),
                        output: json!("reply"),
                        ..Default::default()
                    }),
                }],
            )?;
            let content = topics::trace_content(&store, project, &trace)?.unwrap();
            sizes.push(200 + content.len().div_ceil(4));
        }
        let (short, long) = (sizes[0], sizes[1]);
        assert!(short < 1000 && long > 1000 && short + long < 2000);
        let price = |rate: u64| {
            store.put_resource(
                project,
                "models",
                json!({
                    "id":"tiered","modelName":"tiered","matchPattern":"^tiered$",
                    "pricingTiers":[
                        {"isDefault":true,"prices":{"input":1,"output":2}},
                        {"priority":1,"conditions":[{"usageDetailPattern":"^input$","operator":"gt","value":1000}],
                         "prices":{"input":rate,"output":3}}
                    ]
                }),
            )
        };
        let expected = |rate: usize| (5 * (short + long * rate + 32 * (2 + 3))) as f64;
        price(5)?;
        cost_estimate(&store, project, "topics.startCostEstimate", &input)?;
        let read = || cost_estimate(&store, project, "topics.costEstimate", &input);
        let first = read()?;
        assert_eq!(first["prices"]["estimatedUsd"], expected(5));
        assert!(first.get("requestCounts").is_none());
        assert_eq!(first["tokens"]["inputTokens"], 5 * (short + long));
        assert_eq!(first["tokens"]["embeddingCalls"], 0);
        let mut map = map_models(&store, project, &input)?;
        map["facetIds"] = input["facetIds"].clone();
        assert_eq!(
            topics::estimate(&store, project, &map, now)?["estimatedUsd"],
            expected(5)
        );
        // Reprice the stored sample without another sampling pass.
        price(7)?;
        assert_eq!(read()?["prices"]["perTraceUsd"], expected(7) / 10.);
        Ok(())
    }

    #[test]
    fn forecast_uses_current_model_prices_and_facet_versions() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        store.configure_provider(project, json!({
            "name":"local","model":"default","format":"openai","baseUrl":"http://127.0.0.1:12345/v1"
        }))?;
        let input = json!({
            "facetIds":["sentiment"],
            "summary":{"provider":"local","model":"fixture-summary"},
            "embedding":{"provider":"local","model":"fixture-vector"},
            "clustering":{"provider":"local","model":"default"}
        });
        let now = now_ns();
        for id in ["has-content", "empty", "fresh", "old"] {
            let at = now
                - match id {
                    "fresh" => 1,
                    "old" => 8 * super::super::DAY,
                    _ => 600 * super::super::NANOS,
                };
            store.ingest(
                project,
                &[Record {
                    trace: Trace {
                        id: id.into(),
                        start_ns: at,
                        received_ns: at,
                        ..Default::default()
                    },
                    root: true,
                    observation: (id == "has-content").then(|| Observation {
                        id: id.into(),
                        trace_id: id.into(),
                        kind: "GENERATION".into(),
                        input: json!("request"),
                        output: json!("reply"),
                        ..Default::default()
                    }),
                }],
            )?;
        }
        let start = || cost_estimate(&store, project, "topics.startCostEstimate", &input);
        let read = || cost_estimate(&store, project, "topics.costEstimate", &input);
        start()?;
        assert!(read()?["prices"]["perTraceUsd"].is_null());
        let price = |name: &str, costs: Value| {
            store.put_resource(
                project,
                "models",
                json!({
                    "modelName":name, "matchPattern":format!("^{name}$"),
                    "pricingTiers":[{"isDefault":true,"prices":costs}]
                }),
            )
        };
        price("fixture-summary", json!({"input":0.0,"output":0.01}))?;
        let labels = read()?;
        assert_eq!(labels["sampled"], 2);
        assert_eq!(labels["skipped"]["noContent"], 1);
        assert_eq!(labels["prices"]["perTraceUsd"], 0.16);
        save_facet(
            &store,
            project,
            &json!({
                "facetId":"sentiment","name":"Sentiment","prompt":"Describe the user's reaction freely."
            }),
        )?;
        assert!(read()?.is_null());
        start()?;
        let edited = read()?;
        assert_eq!(edited["inputs"]["facets"][0]["version"], 2);
        assert_eq!(edited["prices"]["embeddingPriced"], false);
        assert!(edited["prices"]["perTraceUsd"].is_null());
        price("fixture-vector", json!({"total":0.005}))?;
        assert_eq!(read()?["prices"]["perTraceUsd"], 0.24);
        Ok(())
    }
}
