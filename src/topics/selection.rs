//! A single trace selection policy for live runs, estimates and previews.
use super::{
    DAY, NANOS, facet_versions, grouped_by_label,
    processing::{MINIMUM, SummaryModels},
};
use crate::{
    model::{Trace, parse_time, stable_id},
    providers::{ORGANIZATION_CONNECTIONS, pricing},
    resources::string_list,
    shared::query::includes,
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

// Matches TOPICS_COST_ESTIMATE_SAMPLE_SIZE in the desktop workspace.
const FORECAST_SAMPLE_SIZE: usize = 50;
const SUMMARY_OVERHEAD: usize = 200;
const SUMMARY_OUTPUT: usize = 32;
const EMBEDDING_INPUT: usize = 32;

pub(super) fn matches_trace(
    store: &Store,
    project: &str,
    trace: &Trace,
    filters: &Value,
) -> Result<bool> {
    let public = trace.public();
    if includes(&public, filters) {
        return Ok(true);
    }
    let rows = store
        .observations(project, Some(&trace.id), None, 10_000, 0)?
        .0;
    Ok(rows.iter().any(|observation| {
        let mut fields = public.clone();
        if let (Some(base), Some(observed)) = (
            fields.as_object_mut(),
            observation.public(project).as_object(),
        ) {
            base.extend(observed.clone());
            base.insert("name".to_owned(), json!(trace.name));
            base.insert("observationName".to_owned(), json!(observation.name));
        }
        includes(&fields, filters)
    }))
}

pub(crate) fn trace_content(store: &Store, project: &str, trace: &Trace) -> Result<Option<String>> {
    let (rows, _) = store.observations(project, Some(&trace.id), Some("GENERATION"), 512, 0)?;
    let conversation: Vec<_> = rows
        .into_iter()
        .filter(|row| !row.input.is_null() && !row.output.is_null())
        .map(|row| {
            json!({"input":row.input,"output":row.output,"model":row.model,"status":row.status_message})
        })
        .collect();
    if conversation.is_empty() {
        return Ok(None);
    }
    let message = json!({
        "name":trace.name,"traceInput":trace.input,"traceOutput":trace.output,"conversation":conversation
    });
    let text = message.to_string();
    if text.len() <= 64_000 {
        return Ok(Some(text));
    }
    // A byte prefix can cut JSON in the middle of the first tool result,
    // losing both the request and the final answer. Keep both ends instead.
    let preview = |value: &Value, limit| {
        let text = value.to_string();
        if text.len() <= limit {
            return value.clone();
        }
        let head = truncate(&text, limit / 2);
        let tail = &text[text.ceil_char_boundary(text.len() - limit / 2)..];
        json!(format!("{head}…{tail}"))
    };
    let last = conversation.len() - 1;
    let excerpts = conversation
        .iter()
        .enumerate()
        .filter(|(i, _)| *i < 2 || last - *i < 2)
        .map(|(_, row)| {
            json!({
                "input":preview(&row["input"], 2400), "output":preview(&row["output"], 2400),
                "status":preview(&row["status"], 256), "model":preview(&row["model"], 128),
            })
        })
        .collect::<Vec<_>>();
    // Each JSON fragment can double in size when quoted as a string.
    Ok(Some(
        json!({
            "name":preview(&message["name"], 256),
            "traceInput":preview(&trace.input, 4000), "traceOutput":preview(&trace.output, 4000),
            "conversation":excerpts, "truncated":true,
        })
        .to_string(),
    ))
}

// A map may span thousands of large conversations. Keep only the identity
// and cache version while fitting, in the same order as the summary budget.
pub(super) struct SelectedTrace {
    pub id: String,
    pub received_ns: i64,
}

impl SelectedTrace {
    pub fn has_content(&self, store: &Store, project: &str) -> Result<bool> {
        // Apply the same limit *before* filtering as trace_content.
        store.access(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM (
                    SELECT data FROM observations WHERE project=?1 AND trace=?2 AND kind='GENERATION'
                    ORDER BY +start_ns,id LIMIT 512
                ) WHERE json_type(data,'$.input')!='null' AND json_type(data,'$.output')!='null')",
            )?;
            Ok(stmt.query_row(params![project,self.id], |row| row.get(0))?)
        })
    }

    fn cached(&self, store: &Store, project: &str, facet: &str, signature: &str) -> Result<bool> {
        store.access(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM topic_summaries
                 WHERE project=?1 AND trace=?2 AND facet=?3 AND signature=?4 AND updated_ns=?5)",
            )?;
            Ok(stmt.query_row(
                params![project, self.id, facet, signature, self.received_ns],
                |row| row.get(0),
            )?)
        })
    }

    pub fn content(&self, store: &Store, project: &str) -> Result<Option<String>> {
        let Some(trace) = store.trace(project, &self.id)? else {
            return Ok(None);
        };
        if trace.received_ns != self.received_ns {
            // Leave a trace that changed mid-run for the next snapshot.
            return Ok(None);
        }
        trace_content(store, project, &trace)
    }
}

pub(super) fn select(
    store: &Store,
    project: &str,
    map: &Value,
    now: i64,
) -> Result<Vec<SelectedTrace>> {
    select_traces(store, project, map, now, false)
}

fn select_traces(
    store: &Store,
    project: &str,
    map: &Value,
    now: i64,
    forecast: bool,
) -> Result<Vec<SelectedTrace>> {
    // The setup card forecasts new work from the last week. Snapshot and
    // backfill selection retain their own range and 30-day default.
    let window = if forecast { 7 } else { 30 };
    let from = map
        .get("fromTimestamp")
        .and_then(parse_time)
        .unwrap_or_else(|| now.saturating_sub(window * DAY));
    let to = map.get("toTimestamp").and_then(parse_time).unwrap_or(now);
    let source = map["source"].as_str().filter(|value| !value.is_empty());
    let sample = map["sample"].as_u64().unwrap_or(100);
    let maturity = if forecast || map["mode"] == "live" {
        map["readinessSeconds"]
            .as_i64()
            .unwrap_or(300)
            .saturating_mul(NANOS)
    } else {
        0
    };
    let cutoff = now.saturating_sub(maturity);
    let filtered = map["filters"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty());
    // Only push the desktop sample limit down when no later step can discard a row.
    let limit = if forecast && !filtered && sample == 100 {
        FORECAST_SAMPLE_SIZE as i64
    } else {
        -1
    };
    let candidates = store.access(|conn| {
        let mut query = conn.prepare(
            "SELECT id,received_ns FROM traces WHERE project=?1 AND start_ns>=?2 AND start_ns<?3
             AND received_ns<=?4 AND (?5 IS NULL OR source=?5) ORDER BY start_ns DESC,id LIMIT ?6",
        )?;
        let rows = query.query_map(params![project, from, to, cutoff, source, limit], |row| {
            Ok(SelectedTrace {
                id: row.get(0)?,
                received_ns: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut selected = Vec::new();
    for trace in candidates {
        if sample < 100
            && u64::from_str_radix(&stable_id(&[&trace.id], 4), 16).unwrap_or_default() % 100
                >= sample
        {
            continue;
        }
        if filtered {
            let Some(row) = store.trace(project, &trace.id)? else {
                continue;
            };
            if !matches_trace(store, project, &row, &map["filters"])? {
                continue;
            }
        }
        selected.push(trace);
        if forecast && selected.len() == FORECAST_SAMPLE_SIZE {
            break;
        }
    }
    if !forecast {
        selected.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    }
    Ok(selected)
}

pub(super) fn summary_budget(map: &Value) -> usize {
    if map["reuseSummariesOnly"] == true {
        0
    } else {
        map["summaryLimit"].as_u64().unwrap_or(usize::MAX as u64) as usize
    }
}

pub(super) fn truncate(value: &str, max: usize) -> &str {
    &value[..value.floor_char_boundary(value.len().min(max))]
}

pub fn estimate(store: &Store, project: &str, map: &Value, now: i64) -> Result<Value> {
    let estimate = estimate_usage(store, project, map, now, false)?;
    let mut usage = estimate.requests.tokens();
    usage["sampled"] = json!(estimate.sampled);
    usage["eligibleTraces"] = json!(estimate.eligible);
    usage["includesNaming"] = json!(false);
    let prices = estimate.requests.prices(store, project, map)?;
    for field in ["estimatedUsd", "summaryPriced", "embeddingPriced"] {
        usage[field] = prices[field].clone();
    }
    Ok(usage)
}

pub(super) struct Estimate {
    pub sampled: usize,
    pub eligible: usize,
    pub requests: RequestCounts,
}

// A histogram lets us reprice a saved sample when the model catalog changes.
// Only input lengths vary. Neither prompts nor trace IDs are needed.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct RequestCounts {
    summaries: BTreeMap<usize, usize>,
    embeddings: usize,
}

// The desktop multiplies this per-trace price by a forecast of *new* traces.
// Cached summaries from a prior run must not lower that unit price.
pub(super) fn estimate_usage(
    store: &Store,
    project: &str,
    map: &Value,
    now: i64,
    forecast: bool,
) -> Result<Estimate> {
    let selected = select_traces(store, project, map, now, forecast)?;
    let sampled = selected.len();
    let ids = string_list(&map["facetIds"]);
    // A preview can be requested before the operator chooses connections.
    let models = if !forecast
        && map["summaryProvider"].is_string()
        && map["embeddingProvider"].is_string()
    {
        Some(SummaryModels::load(store, project, map)?)
    } else {
        None
    };
    let mut budgets = Vec::new();
    for definition in facet_versions(store, project)? {
        if let Some(id) = definition["id"]
            .as_str()
            .filter(|id| ids.iter().any(|s| s == id))
        {
            let signature = models.as_ref().map(|m| m.key(&definition)).transpose()?;
            budgets.push((
                id.to_owned(),
                signature,
                summary_budget(map),
                !grouped_by_label(&definition),
            ));
        }
    }
    let mut traces = 0;
    let mut requests = RequestCounts::default();
    for trace in selected {
        let mut length = None;
        for (facet, signature, remaining, embed) in &mut budgets {
            if *remaining == 0 {
                continue;
            }
            if let Some(signature) = signature.as_deref()
                && trace.cached(store, project, facet, signature)?
            {
                continue;
            }
            if length.is_none() {
                length = Some(trace.content(store, project)?.map_or(0, |text| text.len()));
            }
            let size = length.unwrap_or_default();
            if size == 0 {
                break;
            }
            *remaining -= 1;
            let tokens = size.div_ceil(4) + SUMMARY_OVERHEAD;
            *requests.summaries.entry(tokens).or_default() += 1;
            requests.embeddings += usize::from(*embed);
        }
        let eligible = match length {
            Some(size) => size > 0,
            None => trace.has_content(store, project)?,
        };
        traces += usize::from(eligible);
    }
    if !forecast && traces < MINIMUM {
        requests = RequestCounts::default();
    }
    Ok(Estimate {
        sampled,
        eligible: traces,
        requests,
    })
}

impl RequestCounts {
    pub(super) fn tokens(&self) -> Value {
        let calls: usize = self.summaries.values().sum();
        let input: usize = self
            .summaries
            .iter()
            .map(|(size, count)| size * count)
            .sum();
        json!({
            "summaryCalls":calls,"embeddingCalls":self.embeddings,
            "inputTokens":input,"outputTokens":calls * SUMMARY_OUTPUT,
            "embeddingTokens":self.embeddings * EMBEDDING_INPUT,
        })
    }

    pub(super) fn prices(&self, store: &Store, project: &str, map: &Value) -> Result<Value> {
        // Resolve each model once and select a tier for each distinct request size.
        let cost = |embedding: bool| -> Result<Option<f64>> {
            if (embedding && self.embeddings == 0) || (!embedding && self.summaries.is_empty()) {
                return Ok(Some(0.));
            }
            let (provider, model) = if embedding {
                ("embeddingProvider", "embeddingModel")
            } else {
                ("summaryProvider", "summaryModel")
            };
            let connection = match map[provider].as_str() {
                Some(id) => match store.resource(project, "llm-connections", id)? {
                    Some(row) => row,
                    None => store
                        .resource(DEFAULT_PROJECT, ORGANIZATION_CONNECTIONS, id)?
                        .unwrap_or_default(),
                },
                None => Value::Null,
            };
            let model = map[model]
                .as_str()
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    connection[if embedding { "embeddingModel" } else { "model" }].as_str()
                });
            let catalog = match model {
                Some(name) => pricing::parsed_model(store, Some(project), name)?,
                None => None,
            };
            let unit = |input: usize| -> Option<f64> {
                let usage = if embedding {
                    json!({"input":input,"total":input})
                } else {
                    json!({"input":input,"output":SUMMARY_OUTPUT,"total":input+SUMMARY_OUTPUT})
                };
                if let Some(model) = &catalog
                    && let Some(price) = pricing::estimate_cost(model, &usage)
                {
                    return Some(price);
                }
                // Legacy connections specify USD per million tokens.
                let price = input as f64 * connection["priceInput"].as_f64()?;
                let reply = if embedding {
                    0.
                } else {
                    SUMMARY_OUTPUT as f64 * connection["priceOutput"].as_f64()?
                };
                Some((price + reply) / 1_000_000.)
            };
            if embedding {
                return Ok(unit(EMBEDDING_INPUT).map(|price| price * self.embeddings as f64));
            }
            Ok(self.summaries.iter().try_fold(0., |sum, (&size, &count)| {
                Some(sum + unit(size)? * count as f64)
            }))
        };
        let summary = cost(false)?;
        let embedding = cost(true)?;
        Ok(json!({
            "estimatedUsd":summary.zip(embedding).map(|(a,b)|a+b),
            "summaryPriced":summary.is_some(),"embeddingPriced":embedding.is_some(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Observation, Record};

    #[test]
    fn one_unpriced_size_keeps_the_total_unknown_unless_legacy_rates_apply() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        store.put_resource(
            project,
            "models",
            json!({
                "modelName":"tiered", "matchPattern":"^tiered$",
                "pricingTiers":[
                    {"isDefault":true,"prices":{"total":0.000001}},
                    {"priority":1,"conditions":[{"usageDetailPattern":"^input$","operator":"gt","value":1000}],
                     "prices":{}}
                ]
            }),
        )?;
        let requests = RequestCounts {
            summaries: BTreeMap::from([(300, 1), (1500, 1)]),
            embeddings: 0,
        };
        let map = json!({"summaryModel":"tiered","summaryProvider":"local"});
        let unknown = requests.prices(&store, project, &map)?;
        assert!(unknown["estimatedUsd"].is_null());
        assert_eq!(unknown["summaryPriced"], false);
        store.put_resource(
            project,
            "llm-connections",
            json!({"id":"local","priceInput":2,"priceOutput":3}),
        )?;
        let priced = requests.prices(&store, project, &map)?;
        let expected = (332. + 1500. * 2. + 32. * 3.) / 1_000_000.;
        assert!((priced["estimatedUsd"].as_f64().unwrap() - expected).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn forecast_samples_recent_matches_while_map_limits_apply_to_the_full_selection() -> Result<()>
    {
        let store = Store::memory()?;
        let records = (1..=60)
            .map(|i| {
                let id = format!("{i:03}");
                Record {
                    trace: Trace {
                        id: id.clone(),
                        start_ns: i,
                        received_ns: i,
                        ..Default::default()
                    },
                    observation: Some(Observation {
                        id: id.clone(),
                        trace_id: id,
                        kind: "GENERATION".into(),
                        input: json!("request"),
                        output: json!("reply"),
                        ..Default::default()
                    }),
                    root: true,
                }
            })
            .collect::<Vec<_>>();
        store.ingest(DEFAULT_PROJECT, &records)?;
        let map = json!({"facetIds":["intent"],"readinessSeconds":0});
        assert!(select_traces(&store, DEFAULT_PROJECT, &map, 8 * DAY, true)?.is_empty());
        assert_eq!(select(&store, DEFAULT_PROJECT, &map, 8 * DAY)?.len(), 60);
        assert!(select_traces(&store, DEFAULT_PROJECT, &json!({}), 61, true)?.is_empty());
        let sample = select_traces(&store, DEFAULT_PROJECT, &map, 61, true)?;
        assert_eq!(sample.len(), 50);
        assert_eq!(
            (sample[0].id.as_str(), sample[49].id.as_str()),
            ("060", "011")
        );
        assert_eq!(
            estimate_usage(&store, DEFAULT_PROJECT, &map, 61, true)?
                .requests
                .tokens()["summaryCalls"],
            50
        );
        assert_eq!(
            estimate(&store, DEFAULT_PROJECT, &map, 61)?["summaryCalls"],
            60
        );
        assert_eq!(
            estimate(&store, DEFAULT_PROJECT, &map, 9)?["summaryCalls"],
            0
        );
        let immature = json!({"mode":"live","readinessSeconds":i64::MAX});
        assert!(select(&store, DEFAULT_PROJECT, &immature, 61)?.is_empty());
        Ok(())
    }

    #[test]
    fn long_transcripts_keep_the_request_and_last_result_as_valid_json() -> Result<()> {
        let store = Store::memory()?;
        let trace = Trace {
            id: "large".into(),
            input: json!("检查报告"),
            output: json!("done"),
            ..Default::default()
        };
        let records = (0..6)
            .map(|i| Record {
                trace: trace.clone(),
                root: true,
                observation: Some(Observation {
                    id: i.to_string(),
                    trace_id: trace.id.clone(),
                    kind: "GENERATION".into(),
                    input: json!("长\"\\".repeat(32_000)),
                    output: json!(format!("response-{i}")),
                    start_ns: i,
                    ..Default::default()
                }),
            })
            .collect::<Vec<_>>();
        store.ingest(DEFAULT_PROJECT, &records)?;
        let text = trace_content(&store, DEFAULT_PROJECT, &trace)?.unwrap();
        assert!(text.len() <= 64_000);
        let payload: Value = serde_json::from_str(&text)?;
        assert_eq!(payload["traceInput"], "检查报告");
        assert_eq!(payload["traceOutput"], "done");
        assert_eq!(payload["conversation"][0]["output"], "response-0");
        assert_eq!(payload["conversation"][3]["output"], "response-5");
        assert_eq!(payload["truncated"], true);
        Ok(())
    }
}
