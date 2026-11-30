use super::tracing::{aggregate_scores, includes, paginate};
use crate::{
    model::{cost_total, iso, seconds},
    resources::string_list,
    store::Store,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn request(store: &Store, project: &str, input: &Value, name: &str) -> Result<Value> {
    let baseline = input["baseExperimentId"].as_str();
    let comparisons = string_list(&input["compExperimentIds"]);
    let ids = string_list(&input["itemIds"]);
    let io = name == "experiments.batchIO";
    if comparisons.len() > 20 || ids.len() > 500 {
        bail!("Too many comparison runs or items");
    }
    let cap = input["ioCharLimit"]
        .as_u64()
        .unwrap_or(1000)
        .clamp(1, 10_000) as usize;
    let filters = input["filterByExperiment"].as_array();
    let mut groups = BTreeMap::<String, Vec<Value>>::new();
    for item in store.resources(project, "experiment-items")? {
        let (Some(item_id), Some(run_id), Some(trace_id)) = (
            item["datasetItemId"].as_str(),
            item["experimentId"].as_str(),
            item["traceId"].as_str(),
        ) else {
            continue;
        };
        if (baseline != Some(run_id) && !comparisons.iter().any(|id| id == run_id))
            || (io && !ids.iter().any(|id| id == item_id))
        {
            continue;
        }
        let Some(trace) = store.trace(project, trace_id)? else {
            continue;
        };
        let observations = store
            .observations(project, Some(trace_id), None, 10_000, 0)?
            .0;
        let Some(observation) = observations
            .iter()
            .find(|row| row.kind == "GENERATION")
            .or_else(|| observations.iter().find(|row| row.parent_id.is_none()))
            .or(observations.first())
        else {
            continue;
        };
        if io {
            groups.entry(item_id.to_owned()).or_default().push(json!({
                "experimentId":run_id,"traceId":trace_id,"observationId":observation.id,
                "input":display(item.get("input").unwrap_or(&trace.input),cap),
                "expectedOutput":display(&item["expectedOutput"],cap),
                "output":display(item.get("output").unwrap_or(&trace.output),cap),
            }));
            continue;
        }
        let scores = store
            .scores(project, Some(trace_id), None, i64::MAX as usize, 0)?
            .0;
        let (observation_scores, trace_scores): (Vec<_>, Vec<_>) = scores
            .into_iter()
            .filter(|row| row["observationId"].is_null() || row["observationId"] == observation.id)
            .partition(|row| row["observationId"].is_string());
        let output = json!({
            "experimentId":run_id,"traceId":trace_id,"observationId":observation.id,
            "level":observation.level,"startTime":iso(observation.start_ns),
            "totalCost":cost_total(&observation.cost),"latencyMs":seconds(observation.start_ns,observation.end_ns)*1000.0,
            "observationScores":aggregate_scores(observation_scores),"traceScores":aggregate_scores(trace_scores),
        });
        if filters.is_none_or(|filters| {
            filters
                .iter()
                .filter(|filter| filter["experimentId"] == run_id)
                .all(|filter| includes(&output, &filter["filters"]))
        }) {
            groups.entry(item_id.to_owned()).or_default().push(output);
        }
    }
    if io {
        return Ok(json!(ids.into_iter().map(|item_id| {
            let mut outputs = groups.remove(&item_id).unwrap_or_default();
            let reference = outputs.iter().find(|row| row["experimentId"].as_str() == baseline).or(outputs.first());
            let input = reference.map(|row| row["input"].clone());
            let expected = reference.map(|row| row["expectedOutput"].clone());
            for row in &mut outputs {
                if let Some(fields) = row.as_object_mut() {
                    fields.remove("input");
                    fields.remove("expectedOutput");
                }
            }
            json!({"itemId":item_id,"input":input,"expectedOutput":expected,"outputs":outputs})
        }).collect::<Vec<_>>()));
    }
    let items = groups
        .into_iter()
        .filter(|(_, rows)| {
            (input["itemVisibility"] == "all"
                || baseline.is_none()
                || rows
                    .iter()
                    .any(|row| row["experimentId"].as_str() == baseline))
                && filters.is_none_or(|filters| {
                    filters.iter().all(|filter| {
                        filter["filters"].as_array().is_none_or(Vec::is_empty)
                            || rows
                                .iter()
                                .any(|row| row["experimentId"] == filter["experimentId"])
                    })
                })
        })
        .map(|(id, rows)| json!({"itemId":id,"experiments":rows}))
        .collect::<Vec<_>>();
    if name == "experiments.itemsCount" {
        Ok(json!({"count":items.len()}))
    } else {
        Ok(json!({"data":paginate(items,input)?}))
    }
}

fn display(data: &Value, cap: usize) -> Option<String> {
    (!data.is_null()).then(|| {
        data.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| data.to_string())
            .chars()
            .take(cap)
            .collect()
    })
}
