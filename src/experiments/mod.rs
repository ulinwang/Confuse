mod evaluation;
pub(crate) use evaluation::{evaluation_item, record_manual_score};
use evaluation::{finish_run, recover_evaluation};
pub(crate) mod items;
mod repository;
use crate::{
    datasets::{dataset, history as dataset_history},
    evaluation::legacy::Claim,
    model::{cost_total, iso, now_ns, stable_id},
    providers::{Completion, prepare_completion},
    resources::{read_resource, string_list},
    scores::aggregate_scores,
    shared::{
        fail,
        query::{includes, paginate},
        required,
    },
    store::Store,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let result = match name {
        "datasets.countAllDatasetItems" => {
            json!({"totalCount":run_items(store,project,input)?.len()})
        }
        "datasets.deleteDatasetRuns" => {
            let ids = string_list(&input["datasetRunIds"]);
            if ids.is_empty() || ids.len() > 500 {
                bail!("Choose between 1 and 500 runs");
            }
            let mut rows = Vec::new();
            for id in ids.iter().collect::<BTreeSet<_>>() {
                let row = store
                    .resource(project, "experiments", id)?
                    .filter(|row| {
                        row["id"] == id.as_str()
                            && input["datasetId"]
                                .as_str()
                                .is_none_or(|id| row["datasetId"] == id)
                    })
                    .ok_or_else(|| fail("NOT_FOUND", "Experiment run not found"))?;
                rows.push(row);
            }
            store.transaction(|tx| {
                for row in &rows {
                    Store::delete_experiment(tx, project, required(row, "id")?)?;
                }
                Ok(())
            })?;
            json!(rows)
        }
        "datasets.runsByDatasetId" | "datasets.baseRunDataByDatasetId" => {
            let id = required(input, "datasetId")?;
            let runs = runs(store, project, Some(id), input)?;
            if name == "datasets.baseRunDataByDatasetId" {
                json!(runs)
            } else {
                let count = runs.len();
                json!({ "runs": paginate(runs, input)?, "totalRuns": count })
            }
        }
        "datasets.runById" | "experiments.byId" => {
            let id = input["runId"]
                .as_str()
                .or(input["experimentId"].as_str())
                .context("Run ID is required")?;
            store
                .resource(project, "experiments", id)?
                .filter(|row| {
                    input["datasetId"]
                        .as_str()
                        .is_none_or(|id| row["datasetId"] == id)
                })
                .map(|job| {
                    if name == "experiments.byId" {
                        experiment(job)
                    } else {
                        job
                    }
                })
                .unwrap_or(Value::Null)
        }
        "experiments.createExperiment" => {
            if !input["structuredOutputSchema"].is_null() {
                bail!("Structured output is unavailable for local dataset runs");
            }
            let dataset_id = required(input, "datasetId")?;
            let dataset = dataset(store, project, dataset_id)?;
            let prompt_id = required(input, "promptId")?;
            store
                .resource(project, "prompts", prompt_id)?
                .ok_or_else(|| fail("NOT_FOUND", "Prompt version not found"))?;
            let model = &input["modelConfig"];
            let provider = required(model, "provider")?;
            let connection = store.provider(project, provider)?;
            let run_name = required(input, "runName")?;
            let job = queue_experiment(
                store,
                project,
                json!({
                    "name":run_name,"datasetId":dataset_id,"promptId":prompt_id,"provider":connection.id,
                    "model":required(model,"model")?,"description":input["description"],"datasetVersion":input["datasetVersion"],
                    "metadata":{"prompt_id":prompt_id,"provider":provider,"model":model["model"],
                        "experiment_name":required(input,"name")?,"experiment_run_name":run_name,
                        "dataset_name":dataset["name"], "model_params":model["modelParams"]},
                }),
            )?;
            json!({ "success":true,"datasetId":dataset_id,"runId":job["id"],"runName":run_name })
        }
        "experiments.validateConfig" => validation(store, project, input)?,
        "experiments.all" | "experiments.countAll" => {
            let runs = runs(store, project, input["datasetId"].as_str(), input)?;
            if name == "experiments.countAll" {
                json!({ "count":runs.len() })
            } else {
                json!({ "data":paginate(runs,input)? })
            }
        }
        "experiments.mostRecent" => {
            let to = now_ns();
            let from = iso(to - 365 * 86_400_000_000_000_i64);
            let mut page = input.clone();
            let mut filters = input["filter"].as_array().cloned().unwrap_or_default();
            filters.retain(|filter| filter["column"] != "startTime");
            filters
                .push(json!({"column":"startTime","type":"datetime","operator":">=","value":from}));
            page["filter"] = json!(filters);
            page["orderBy"] = json!({"column":"startTime","order":"DESC"});
            json!({"data":paginate(runs(store,project,None,&page)?,&page)?,"dateRange":{"from":from,"to":iso(to)}})
        }
        "experiments.byProjectId" => {
            json!({"experimentNames":runs(store,project,None,input)?.into_iter().map(|run| json!({
                "experimentId": run["id"], "experimentName": run["experimentName"], "startTime": run["startTime"],
                "datasetId": run["datasetId"], "datasetName": run["datasetName"],
            })).collect::<Vec<_>>()})
        }
        "experiments.metrics" | "datasets.runsByDatasetIdMetrics" => {
            let legacy = name == "datasets.runsByDatasetIdMetrics";
            let ids = string_list(&input[if legacy { "runIds" } else { "experimentIds" }]);
            let rows = run_metrics(store, project, input, &ids, legacy)?;
            if legacy {
                json!({"runs":rows})
            } else {
                json!(rows)
            }
        }
        "experiments.filterOptions"
        | "datasets.runFilterOptions"
        | "datasets.runItemFilterOptions" => {
            run_filter_options(store, project, input, name == "experiments.filterOptions")?
        }
        "experiments.itemsFilterOptions" => {
            let mut options = run_filter_options(store, project, input, true)?;
            let ids = string_list(&input["experimentIds"]);
            let traces: BTreeSet<_> = store
                .resources(project, "experiment-items")?
                .into_iter()
                .filter(|item| {
                    item["experimentId"]
                        .as_str()
                        .is_some_and(|id| ids.iter().any(|run| run == id))
                })
                .filter_map(|item| item["traceId"].as_str().map(str::to_owned))
                .collect();
            let mut columns = [BTreeSet::new(), BTreeSet::new()];
            for row in store.scores(project, None, None, i64::MAX as usize, 0)?.0 {
                if row["traceId"]
                    .as_str()
                    .is_some_and(|id| traces.contains(id))
                    && let (Some(name), Some(kind), Some(source)) = (
                        row["name"].as_str(),
                        row["dataType"].as_str(),
                        row["source"].as_str(),
                    )
                {
                    columns[usize::from(row["observationId"].is_null())].insert((
                        name.to_owned(),
                        kind.to_owned(),
                        source.to_owned(),
                    ));
                }
            }
            for (key, columns) in ["obs_score_columns", "trace_score_columns"]
                .into_iter()
                .zip(columns)
            {
                options[key]=json!(columns.into_iter().map(|(name,kind,source)|json!({"name":name,"dataType":kind,"source":source})).collect::<Vec<_>>());
            }
            options
        }
        "datasets.runItemsByRunId" | "datasets.runItemsByItemId" => {
            let rows = run_items(store, project, input)?;
            let total = rows.len();
            let items = paginate(rows, input)?;
            json!({ "runItems":items,"totalRunItems":total })
        }
        _ => {
            return Err(fail(
                "NOT_IMPLEMENTED",
                format!("Workspace procedure is unavailable: {name}"),
            ));
        }
    };
    Ok(result)
}

fn experiment(mut job: Value) -> Value {
    job["experimentId"] = job["id"].clone();
    job["experimentName"] = job["metadata"]
        .get("experiment_name")
        .unwrap_or(&job["name"])
        .clone();
    job["experimentRunName"] = job["name"].clone();
    job["datasetName"] = job["metadata"]["dataset_name"].clone();
    job["startTime"] = job["createdAt"].clone();
    job["endTime"] = job["finishedAt"].clone();
    job["itemCount"] = json!(
        job["completed"].as_u64().unwrap_or_default() + job["failed"].as_u64().unwrap_or_default()
    );
    job["errorCount"] = json!(
        job["failed"].as_u64().unwrap_or_default()
            + job["evaluationFailed"].as_u64().unwrap_or_default()
    );
    if !job["prompts"].is_array() {
        job["prompts"] = json!([]);
    }
    job
}

fn run_items(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
    let candidates = store.resources(project, "experiments")?;
    let items = string_list(&input["datasetItemIds"]);
    let runs = string_list(&input["datasetRunIds"]);
    let mut rows = Vec::new();
    for mut row in store.resources(project, "experiment-items")? {
        let Some(job) = candidates
            .iter()
            .find(|job| job["id"] == row["experimentId"])
        else {
            continue;
        };
        row["datasetRunId"] = row["experimentId"].clone();
        row["datasetId"] = job["datasetId"].clone();
        if input["datasetId"]
            .as_str()
            .is_some_and(|id| row["datasetId"] != id)
            || input["datasetRunId"]
                .as_str()
                .or_else(|| input["runId"].as_str())
                .is_some_and(|id| row["experimentId"] != id)
            || input["datasetItemId"]
                .as_str()
                .is_some_and(|id| row["datasetItemId"] != id)
            || (!items.is_empty() && !items.iter().any(|id| row["datasetItemId"] == *id))
            || (!runs.is_empty() && !runs.iter().any(|id| row["experimentId"] == *id))
            || !includes(&row, &input["filter"])
        {
            continue;
        }
        rows.push(row);
    }
    Ok(rows)
}

fn run_metrics(
    store: &Store,
    project: &str,
    input: &Value,
    ids: &[String],
    legacy: bool,
) -> Result<Vec<Value>> {
    if ids.is_empty() || ids.len() > 500 {
        return Ok(Vec::new());
    }
    let jobs = store.resources(project, "experiments")?;
    let items = store.resources(project, "experiment-items")?;
    let scores = store.scores(project, None, None, i64::MAX as usize, 0)?.0;
    let mut rows = Vec::new();
    for id in ids {
        let Some(job) = jobs.iter().find(|row| {
            row["id"] == id.as_str()
                && input["datasetId"]
                    .as_str()
                    .is_none_or(|dataset| row["datasetId"] == dataset)
        }) else {
            continue;
        };
        let mut cost = 0.0;
        let mut latency = 0.0;
        let mut measurements = 0;
        let mut traces = BTreeSet::new();
        let mut count = 0;
        for item in items
            .iter()
            .filter(|item| item["experimentId"] == id.as_str())
        {
            count += 1;
            if let Some(trace_id) = item["traceId"].as_str() {
                traces.insert(trace_id);
                for obs in store
                    .observations(project, Some(trace_id), None, 10_000, 0)?
                    .0
                {
                    cost += cost_total(&obs.cost).unwrap_or_default();
                    latency += crate::model::seconds(obs.start_ns, obs.end_ns);
                    measurements += 1;
                }
            }
        }
        let unique_scores = scores
            .iter()
            .filter(|s| s["traceId"].as_str().is_some_and(|id| traces.contains(id)));
        let run_scores = aggregate_scores(
            scores
                .iter()
                .filter(|s| s["datasetRunId"] == id.as_str())
                .cloned()
                .collect(),
        );
        let average = (measurements > 0).then(|| latency / f64::from(measurements));
        rows.push(if legacy {
            json!({"id":id,"name":job["name"],"countRunItems":count,"totalCost":cost,"avgLatency":average,
                "avgTotalCost":(count>0).then(||cost/f64::from(count)),
                "scores":aggregate_scores(unique_scores.cloned().collect()),"runScores":run_scores})
        } else {
            let (observations, trace): (Vec<_>,Vec<_>) = unique_scores.cloned().partition(|s|s["observationId"].is_string());
            json!({"id":id,"totalCost":cost,"latencyAvg":average,"traceItemScores":aggregate_scores(trace),
                "observationItemScores":aggregate_scores(observations),"experimentScores":run_scores})
        });
    }
    Ok(rows)
}

fn run_filter_options(
    store: &Store,
    project: &str,
    input: &Value,
    experiment: bool,
) -> Result<Value> {
    let mut numeric = BTreeSet::new();
    let mut boolean = BTreeSet::new();
    let mut categorical = BTreeMap::<String, BTreeSet<String>>::new();
    let mut levels = BTreeMap::<String, BTreeMap<String, BTreeSet<&str>>>::new();
    for row in store.scores(project, None, None, i64::MAX as usize, 0)?.0 {
        if experiment && row["traceId"].is_null() {
            continue;
        }
        if !includes(&row, &input["startTimeFilter"])
            || (input["timestampFilter"].is_object()
                && !includes(&row, &json!([input["timestampFilter"]])))
        {
            continue;
        }
        let Some(name) = row["name"].as_str() else {
            continue;
        };
        let kind = row["dataType"].as_str().unwrap_or_default();
        if experiment {
            levels
                .entry(kind.to_owned())
                .or_default()
                .entry(name.to_owned())
                .or_default()
                .insert(if row["observationId"].is_null() {
                    "trace"
                } else {
                    "observation"
                });
        }
        match kind {
            "NUMERIC" => {
                numeric.insert(name.to_owned());
            }
            "BOOLEAN" => {
                boolean.insert(name.to_owned());
            }
            "CATEGORICAL" => {
                if let Some(value) = row["stringValue"].as_str() {
                    categorical
                        .entry(name.to_owned())
                        .or_default()
                        .insert(value.to_owned());
                }
            }
            _ => {}
        }
    }
    let categories = categorical
        .into_iter()
        .map(|(label, values)| json!({"label":label,"values":values}))
        .collect::<Vec<_>>();
    Ok(if experiment {
        let datasets = runs(store, project, None, &Value::Null)?
            .into_iter()
            .filter(|run| includes(run, &input["startTimeFilter"]))
            .filter_map(|run| run["datasetId"].as_str().map(str::to_owned))
            .collect::<BTreeSet<_>>();
        json!({"scores_avg":numeric,"score_categories":categories,"score_booleans":boolean,
            "score_name_levels_numeric":levels.remove("NUMERIC").unwrap_or_default(),
            "score_name_levels_categorical":levels.remove("CATEGORICAL").unwrap_or_default(),
            "score_name_levels_boolean":levels.remove("BOOLEAN").unwrap_or_default(),"experimentDatasetIds":datasets})
    } else {
        json!({"agg_scores_avg":numeric,"agg_score_categories":categories,"agg_score_booleans":boolean})
    })
}

fn runs(
    store: &Store,
    project: &str,
    dataset_id: Option<&str>,
    input: &Value,
) -> Result<Vec<Value>> {
    Ok(store
        .resources(project, "experiments")?
        .into_iter()
        .map(experiment)
        .filter(|row| {
            dataset_id.is_none_or(|id| row["datasetId"] == id) && includes(row, &input["filter"])
        })
        .collect())
}

fn validation(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let id = required(input, "datasetId")?;
    dataset(store, project, id)?;
    let prompt = store
        .resource(project, "prompts", required(input, "promptId")?)?
        .ok_or_else(|| fail("NOT_FOUND", "Prompt version not found"))?;
    let version = dataset_history::requested(input, "datasetVersion")?;
    let rows = dataset_history::items_at(store, project, id, version)?
        .into_iter()
        .filter(|row| row["status"] != "ARCHIVED")
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return Ok(json!({"isValid":false,"message":"The dataset has no active items"}));
    }
    let encoded = prompt["prompt"].to_string();
    let mut variables = BTreeMap::new();
    for (offset, _) in encoded.match_indices("{{") {
        let start = offset + 2;
        if let Some((name, _)) = encoded[start..].split_once("}}") {
            let name = name.trim();
            let count = rows
                .iter()
                .filter(|row| row["input"].get(name).is_some())
                .count();
            if count != rows.len() {
                return Ok(
                    json!({"isValid":false,"message":format!("Some items have no {name} value")}),
                );
            }
            variables.insert(name.to_owned(), count);
        }
    }
    Ok(json!({"isValid":true,"totalItems":rows.len(),"variablesMap":variables}))
}

pub(crate) fn queue_experiment(store: &Store, project: &str, mut data: Value) -> Result<Value> {
    let _ = required(&data, "name")?;
    let dataset = store
        .resource(project, "datasets", required(&data, "datasetId")?)?
        .context("Choose a dataset")?;
    let dataset = required(&dataset, "id")?;
    let _ = store.provider(project, required(&data, "provider")?)?;
    let latest = dataset_history::latest(store, project, dataset)?;
    let requested = dataset_history::requested(&data, "datasetVersion")?;
    let version = latest.map(|latest| requested.map_or(latest, |at| at.min(latest)));
    data["datasetId"] = json!(dataset);
    data["datasetVersion"] = json!(version.map(dataset_history::timestamp));
    data["status"] = json!("Queued");
    store.put_resource(project, "experiments", data)
}

pub(crate) async fn run_experiment(store: &Store, project: &str, job: &Value) -> Result<()> {
    let id = required(job, "id")?;
    let dataset = required(job, "datasetId")?;
    let provider = store.provider(project, required(job, "provider")?)?;
    let prompt = job["promptId"]
        .as_str()
        .map(|id| {
            store
                .resource(project, "prompts", id)?
                .context("Experiment prompt version is unavailable")
        })
        .transpose()?;
    let model = job["model"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(&provider.model);
    store.put_resource(project, "experiments", json!({"id":id,"status":"Running"}))?;
    let parameters = job
        .get("modelParams")
        .unwrap_or(&job["metadata"]["model_params"]);
    // Persist only parameters used by the completion adapter, not arbitrary
    // provider options or the rest of the experiment metadata.
    let mut recorded = json!({});
    for key in ["temperature", "top_p", "max_tokens"] {
        if parameters[key].is_number() {
            recorded[key] = parameters[key].clone();
        }
    }
    let mut complete = 0;
    let mut failures = 0;
    let evaluator = job["evaluator"].as_str().filter(|s| !s.is_empty());
    let version = dataset_history::requested(job, "datasetVersion")?;
    for item in dataset_history::items_at(store, project, dataset, version)?
        .into_iter()
        .filter(|item| item["status"] != "ARCHIVED")
    {
        let item_id = required(&item, "id")?;
        let run_id = stable_id(&[id, item_id], 16);
        let saved = store.transaction(|tx| {
            let saved = read_resource(tx, project, "experiment-items", &run_id)?;
            if let (Some(saved), Some(reference)) = (&saved, evaluator) {
                recover_evaluation(tx, project, saved, reference)?;
            }
            Ok(saved)
        })?;
        if let Some(saved) = saved {
            // Both outcomes are final for this run. Older completed items did
            // not carry a status and must not cause a second model request.
            if saved["status"] == "Failed" {
                failures += 1;
            } else {
                complete += 1;
            }
            continue;
        }
        let start = now_ns();
        let result = async {
            let messages = if let Some(prompt) = &prompt {
                crate::prompts::render_messages(&prompt["prompt"], &item["input"])?
            } else {
                // Raw dataset rows are data, never chat roles.
                let input = item["input"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| item["input"].to_string());
                vec![json!({"role":"user","content":input})]
            };
            provider
                .complete_messages(project, Some(model), &messages, parameters)
                .await
        }
        .await;
        match result {
            Ok((output, usage)) => {
                let mut entry = prepare_completion(
                    store,
                    project,
                    Completion {
                        source: "Experiment",
                        name: job["name"].as_str().unwrap_or("Experiment").to_owned(),
                        model: Some(model.to_owned()),
                        model_parameters: recorded.clone(),
                        input: item["input"].clone(),
                        output: json!(output),
                        usage,
                        start,
                        prompt_name: prompt
                            .as_ref()
                            .and_then(|prompt| prompt["name"].as_str().map(str::to_owned)),
                        prompt_version: prompt
                            .as_ref()
                            .and_then(|prompt| prompt["version"].as_i64()),
                        ..Default::default()
                    },
                )?;
                let claim = store.transaction(|tx| {
                    // Do not expose the trace until its dataset context and
                    // any automatic evaluator reservation are visible too.
                    entry.trace.received_ns = now_ns();
                    Store::write_records(tx, project, std::slice::from_ref(&entry))?;
                    let trace = &entry.trace.id;
                    let mut saved = json!({
                        "id":run_id,"experimentId":id,"datasetItemId":item_id,
                        "traceId":trace,"output":output,"input":item["input"],
                        "expectedOutput":item["expectedOutput"],"datasetItemMetadata":item["metadata"],
                        "datasetItemVersion":item["validFrom"],"score":null,"status":"Complete"
                    });
                    let mut claim = None;
                    if let Some(reference) = evaluator {
                        if let Some(judge) = read_resource(tx, project, "evaluators", reference)? {
                            claim = Claim::reserve(tx, project, trace, judge)?;
                            if let Some(claim) = &claim {
                                saved["status"] = json!("Running");
                                saved["evaluatorId"] = json!(claim.evaluator_id()?);
                                saved["evaluationStatus"] = json!("Running");
                            }
                        } else {
                            saved["status"] = json!("Partial");
                            saved["evaluatorReference"] = json!(reference);
                            saved["evaluationStatus"] = json!("Failed");
                            saved["evaluationError"] = json!("Evaluator not found");
                        }
                    }
                    Store::write_resource(tx, project, "experiment-items", saved)?;
                    Ok(claim)
                })?;
                if let Some(claim) = claim {
                    let result = claim.run(store, project, &item["expectedOutput"]).await;
                    store.transaction(|tx| {
                        // Do not recreate a deleted item, overwrite a replacement,
                        // or let a late failure erase a successful manual score.
                        let Some(current) =
                            read_resource(tx, project, "experiment-items", &run_id)?
                        else {
                            return Ok(());
                        };
                        if current["traceId"] != entry.trace.id
                            || current["evaluationStatus"] != "Running"
                        {
                            return Ok(());
                        }
                        let result = match result {
                            Ok(_) if current["expectedOutput"] != item["expectedOutput"] => Err(
                                anyhow::anyhow!("Experiment reference changed while evaluating"),
                            ),
                            Ok(score) => claim
                                .finish(tx, project, score)?
                                .context("Evaluation target no longer exists"),
                            Err(error) => Err(error),
                        };
                        let update = match result {
                            Ok(score) => json!({"id":run_id,"status":"Complete","score":score,
                                "evaluationStatus":"Complete"}),
                            Err(error) => {
                                json!({"id":run_id,"status":"Partial","evaluationStatus":"Failed",
                                "evaluationError":error.to_string()})
                            }
                        };
                        Store::write_resource(tx, project, "experiment-items", update)?;
                        Ok(())
                    })?;
                }
                complete += 1;
            }
            Err(error) => {
                store.put_resource(
                    project,
                    "experiment-items",
                    json!({"id":run_id,"experimentId":id,"datasetItemId":item_id,
                    "error":error.to_string(),"status":"Failed"}),
                )?;
                failures += 1;
            }
        }
    }
    let evaluation_failures = store
        .transaction(|tx| finish_run(tx, project, job, complete, failures, json!(iso(now_ns()))))?;
    let summary = if evaluation_failures > 0 {
        format!(
            "Generated {complete} · Generation errors {failures} · Evaluation errors {evaluation_failures}"
        )
    } else {
        format!("{complete} completed · {failures} failed")
    };
    store.notify(
        project,
        "Experiment",
        &summary,
        if failures == 0 && evaluation_failures == 0 {
            "success"
        } else {
            "warning"
        },
        Some(id),
        true,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};

    #[tokio::test]
    async fn dataset_run_preserves_chat_roles_parameters_and_literal_braces() -> Result<()> {
        let store = Store::memory()?;
        let project = crate::store::DEFAULT_PROJECT;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        store.configure_provider(
            project,
            json!({
                "name":"relay","model":"default","format":"openai",
                "baseUrl":format!("http://{}/v1", listener.local_addr()?)
            }),
        )?;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                tx.send(body).unwrap();
                async { Json(json!({"choices":[{"message":{"content":"answer"}}]})) }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dataset = store.put_resource(project, "datasets", json!({"name":"items"}))?;
        store.put_resource(
            project,
            "dataset-items",
            json!({
                "datasetId":dataset["id"],"input":{"q":"literal {{z}}","z":"ignored"}
            }),
        )?;
        let prompt = store.put_resource(
            project,
            "prompts",
            json!({
                "name":"chat","type":"chat","prompt":[
                    {"role":"system","content":"Classify the text."},
                    {"role":"user","content":"Text: {{ q }}"}
                ]
            }),
        )?;
        let params = json!({"max_tokens":6,"temperature":0,"top_p":0.8});
        let run = request(
            &store,
            project,
            "experiments.createExperiment",
            &json!({
                "datasetId":dataset["id"],"promptId":prompt["id"],"runName":"first","name":"example",
                "modelConfig":{"provider":"relay","model":"deepseek-flash","modelParams":params}
            }),
        )?;
        let job = store
            .resource(project, "experiments", required(&run, "runId")?)?
            .unwrap();
        run_experiment(&store, project, &job).await?;
        server.abort();
        assert_eq!(
            rx.try_recv()?,
            json!({
                "model":"deepseek-flash","max_tokens":6,"temperature":0,"top_p":0.8,
                "messages":[{"role":"system","content":"Classify the text."},
                    {"role":"user","content":"Text: literal {{z}}"}]
            })
        );
        let (obs, n) = store.observations(project, None, Some("GENERATION"), 5, 0)?;
        assert_eq!(n, 1);
        assert_eq!(obs[0].model_parameters, params);
        assert_eq!(obs[0].input["q"], "literal {{z}}");
        Ok(())
    }
}
