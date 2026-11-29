use super::{
    dataset_history, dataset_media, fail,
    tracing::{aggregate_scores, includes, paginate},
};
use crate::{
    desktop::required,
    model::{cost_total, iso, now_ns},
    resources::string_list,
    store::Store,
    workspace::queue_experiment,
};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let result = match name {
        "datasets.getItemMediaUploadUrl"
        | "datasets.markItemMediaUploadComplete"
        | "datasets.itemMediaByItemId" => dataset_media::request(store, project, name, input)?,
        "datasets.hasAny" => json!(!store.resources(project, "datasets")?.is_empty()),
        "datasets.allDatasetMeta" | "datasets.allNamesAndIds" => {
            json!(store.resources(project, "datasets")?)
        }
        "datasets.allDatasets" => {
            let rows = dataset_list(store, project, input)?;
            let count = rows.len();
            json!({ "datasets": paginate(rows, input)?, "totalDatasets": count })
        }
        "datasets.byId" => store
            .resource(project, "datasets", required(input, "datasetId")?)?
            .unwrap_or(Value::Null),
        "datasets.getRemoteExperiment" => {
            let row = dataset(store, project, required(input, "datasetId")?)?;
            if row["remoteExperimentUrl"].is_null() {
                Value::Null
            } else {
                json!({"url":row["remoteExperimentUrl"],"payload":row["remoteExperimentPayload"],
                    "enabled":row["remoteExperimentEnabled"],"displaySecretKey":row["remoteExperimentDisplaySecretKey"],
                    "displayHeaders":row["remoteExperimentDisplayHeaders"]})
            }
        }
        "datasets.allDatasetsMetrics" => {
            let ids = string_list(&input["datasetIds"]);
            let items = store.resources(project, "dataset-items")?;
            let runs = store.resources(project, "experiments")?;
            json!({ "metrics": ids.iter().map(|id| {
                let dataset_runs: Vec<_> = runs.iter().filter(|run| run["datasetId"] == **id).collect();
                json!({
                    "id": id, "countDatasetItems": items.iter().filter(|item| item["datasetId"] == **id && item["status"] != "ARCHIVED").count(),
                    "countDatasetRuns": dataset_runs.len(),
                    "lastRunAt": dataset_runs.iter().filter_map(|run|run["createdAt"].as_str()).max(),
                })
            }).collect::<Vec<_>>() })
        }
        "datasets.createDataset" | "datasets.updateDataset" => {
            let id = if name == "datasets.updateDataset" {
                Some(required(input, "datasetId")?)
            } else {
                None
            };
            if let Some(id) = id {
                dataset(store, project, id)?;
            }
            let requested = required(input, "name")?.trim();
            if requested.len() > 512
                || requested.contains(['<', '>', '\0'])
                || requested.split('/').any(|part| part.is_empty())
            {
                bail!("Invalid dataset name");
            }
            if store
                .resources(project, "datasets")?
                .iter()
                .any(|dataset| dataset["name"] == requested && dataset["id"].as_str() != id)
            {
                return Err(fail("CONFLICT", "A dataset with this name already exists"));
            }
            let mut value = json!({ "id":id,"name":requested });
            for field in [
                "description",
                "inputSchema",
                "expectedOutputSchema",
                "metadata",
            ] {
                if let Some(supplied) = input.get(field) {
                    value[field] = json_field(supplied)?;
                }
            }
            json!({ "success":true,"dataset":store.put_resource(project,"datasets",value)? })
        }
        "datasets.deleteDataset" => {
            let id = required(input, "datasetId")?;
            let dataset = dataset(store, project, id)?;
            store.transaction(|tx| Store::delete_dataset(tx, project, id))?;
            dataset
        }
        "datasets.duplicateDataset" => duplicate(store, project, required(input, "datasetId")?)?,
        "datasets.deleteMany" => delete_many(store, project, input)?,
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
        "datasets.datasetItemsBasedOnTraceOrObservation" => {
            let trace = required(input, "traceId")?;
            json!(
                store
                    .resources(project, "dataset-items")?
                    .into_iter()
                    .filter(|item| item["sourceTraceId"] == trace
                        && item["sourceObservationId"] == input["observationId"])
                    .collect::<Vec<_>>()
            )
        }
        "datasets.countItemsByDatasetId" | "datasets.itemsByDatasetId" => {
            let id = required(input, "datasetId")?;
            dataset(store, project, id)?;
            let rows = items(store, project, id, input)?;
            let count = rows.len();
            if name == "datasets.countItemsByDatasetId" {
                json!(count)
            } else {
                let mut page = paginate(rows, input)?;
                for item in &mut page {
                    item["mediaReferences"] = json!(dataset_media::resolve(store, project, item)?);
                }
                json!({ "datasetItems": page, "totalDatasetItems": count })
            }
        }
        "datasets.listDatasetVersions" | "datasets.itemVersionHistory" => {
            let id = required(input, "datasetId")?;
            dataset(store, project, id)?;
            let item = (name == "datasets.itemVersionHistory")
                .then(|| required(input, "itemId"))
                .transpose()?;
            dataset_history::list(store, project, id, item)?
        }
        "datasets.countChangesSinceVersion" => {
            let id = required(input, "datasetId")?;
            dataset(store, project, id)?;
            let since = dataset_history::requested(input, "version")?
                .context("A dataset version is required")?;
            dataset_history::changes(store, project, id, since)?
        }
        "datasets.itemById" | "datasets.itemByIdAtVersion" => {
            let id = input["datasetItemId"]
                .as_str()
                .or(input["itemId"].as_str())
                .context("Dataset item ID is required")?;
            if let Some(version) = dataset_history::requested(input, "version")? {
                let dataset_id = required(input, "datasetId")?;
                dataset(store, project, dataset_id)?;
                dataset_history::item_at(store, project, dataset_id, id, version)?
                    .unwrap_or_default()
            } else {
                store
                    .resource(project, "dataset-items", id)?
                    .filter(|item| {
                        item["id"] == id
                            && input["datasetId"]
                                .as_str()
                                .is_none_or(|id| item["datasetId"] == id)
                    })
                    .unwrap_or_default()
            }
        }
        "datasets.createDatasetItem" | "datasets.updateDatasetItem" => {
            let id = required(input, "datasetId")?;
            dataset(store, project, id)?;
            let mut data = item_fields(input)?;
            if name == "datasets.updateDatasetItem" {
                let previous = store
                    .resource(project, "dataset-items", required(input, "datasetItemId")?)?
                    .filter(|row| row["datasetId"] == id)
                    .ok_or_else(|| fail("NOT_FOUND", "Dataset item not found"))?;
                data["id"] = previous["id"].clone();
            }
            if name == "datasets.createDatasetItem"
                && let Some(id) = input["id"].as_str()
            {
                data["id"] = json!(id);
            }
            store.put_resource(project, "dataset-items", data)?
        }
        "datasets.createManyDatasetItems" => {
            let items = input["items"]
                .as_array()
                .context("Dataset items are required")?;
            if items.is_empty() || items.len() > 1000 {
                bail!("Provide 1 to 1000 dataset items");
            }
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                let dataset_id = required(item, "datasetId")?;
                dataset(store, project, dataset_id)?;
                let mut row = item_fields(item)?;
                if let Some(id) = item["id"].as_str().filter(|id| !id.is_empty()) {
                    row["id"] = json!(id);
                }
                rows.push(row);
            }
            store.transaction(|tx| {
                for row in rows {
                    if let Some(id) = row["id"].as_str() {
                        let duplicate = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind='dataset-items' AND id=?2)",
                            params![project,id], |r| r.get::<_,bool>(0)
                        )?;
                        if duplicate {
                            return Err(fail("CONFLICT", "Dataset item ID already exists"));
                        }
                    }
                    Store::write_resource(tx, project, "dataset-items", row)?;
                }
                Ok(())
            })?;
            json!({"success":true})
        }
        "datasets.deleteDatasetItem" => {
            let id = required(input, "datasetItemId")?;
            let existing = store
                .resource(project, "dataset-items", id)?
                .filter(|row| {
                    input["datasetId"]
                        .as_str()
                        .is_none_or(|id| row["datasetId"] == id)
                })
                .ok_or_else(|| fail("NOT_FOUND", "Dataset item not found"))?;
            store.delete_resource(project, "dataset-items", required(&existing, "id")?)?;
            existing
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
            let connection = store
                .resources(project, "llm-connections")?
                .into_iter()
                .find(|item| item["name"] == provider || item["id"] == provider)
                .context("Choose a local model connection")?;
            let run_name = required(input, "runName")?;
            let job = queue_experiment(
                store,
                project,
                json!({
                    "name":run_name,"datasetId":dataset_id,"promptId":prompt_id,"provider":connection["id"],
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
        "datasets.countAllDatasetItems" => {
            json!({"totalCount":run_items(store,project,input)?.len()})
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

fn duplicate(store: &Store, project: &str, id: &str) -> Result<Value> {
    let dataset = dataset(store, project, id)?;
    let original = required(&dataset, "name")?;
    store.transaction(|tx| {
        let mut next = None;
        for index in 1..10000 {
            let name = if index == 1 { format!("{original} (copy)") } else { format!("{original} (copy {index})") };
            let exists = tx.query_row("SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind='datasets' AND name=?2)",
                params![project,name],|row|row.get::<_,bool>(0))?;
            if !exists {
                next = Some(name);
                break;
            }
        }
        let name = next.context("No name is available for the copy")?;
        let copy = Store::write_resource(tx,project,"datasets",json!({"name":name,
            "description":dataset["description"],"metadata":dataset["metadata"],
            "inputSchema":dataset["inputSchema"],"expectedOutputSchema":dataset["expectedOutputSchema"]}))?;
        let mut query = tx.prepare("SELECT data FROM resources WHERE project=?1 AND kind='dataset-items'
            AND json_extract(data,'$.datasetId')=?2 ORDER BY created_ns,id")?;
        let items = query.query_map(params![project,id], |row|row.get::<_,String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for value in items {
            let item: Value = crate::store::decode(&value)?;
            Store::write_resource(tx,project,"dataset-items",json!({"datasetId":copy["id"],
                "input":item["input"],"expectedOutput":item["expectedOutput"],"metadata":item["metadata"],
                "status":item["status"],"sourceTraceId":item["sourceTraceId"],"sourceObservationId":item["sourceObservationId"],
                "mediaReferences":item["mediaReferences"]}))?;
        }
        Ok(json!({"id":copy["id"]}))
    })
}

fn delete_many(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let ids = string_list(&input["datasetIds"]);
    let paths = string_list(&input["folderPaths"]);
    let all = input["isBatchAction"] == true;
    let query = &input["query"];
    if (!all && ids.is_empty() && paths.is_empty())
        || (all && !query.is_object())
        || ids.len() + paths.len() > 1000
    {
        bail!("Select datasets or folders to delete");
    }
    let targets = store
        .resources(project, "datasets")?
        .into_iter()
        .filter(|row| {
            let name = row["name"].as_str().unwrap_or_default();
            if all {
                let prefix = query["pathPrefix"]
                    .as_str()
                    .unwrap_or_default()
                    .trim_matches('/');
                let text = query["searchQuery"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase();
                (prefix.is_empty() || name.starts_with(&format!("{prefix}/")))
                    && name.to_lowercase().contains(&text)
                    && includes(row, &query["filter"])
            } else {
                ids.iter().any(|id| row["id"] == *id)
                    || paths.iter().any(|path| {
                        !path.trim_matches('/').is_empty()
                            && name.starts_with(&format!("{}/", path.trim_matches('/')))
                    })
            }
        })
        .collect::<Vec<_>>();
    let count = store.transaction(|tx| {
        let mut count = 0;
        for row in targets {
            count += usize::from(Store::delete_dataset(tx, project, required(&row, "id")?)?);
        }
        Ok(count)
    })?;
    Ok(json!({"deletedCount":count}))
}

fn dataset(store: &Store, project: &str, id: &str) -> Result<Value> {
    store
        .resource(project, "datasets", id)?
        .filter(|row| row["id"] == id)
        .ok_or_else(|| fail("NOT_FOUND", "Dataset not found"))
}

fn json_field(value: &Value) -> Result<Value> {
    match value.as_str() {
        Some(text) if text.trim().is_empty() => Ok(Value::Null),
        Some(text) => Ok(serde_json::from_str(text).context("Invalid JSON")?),
        None => Ok(value.clone()),
    }
}

fn item_fields(input: &Value) -> Result<Value> {
    let mut data = json!({ "datasetId":required(input,"datasetId")? });
    for key in ["input", "expectedOutput", "metadata"] {
        if let Some(value) = input.get(key) {
            data[key] = json_field(value)?;
        }
    }
    for key in ["status", "sourceTraceId", "sourceObservationId"] {
        if let Some(value) = input.get(key) {
            data[key] = value.clone();
        }
    }
    if !data["status"].is_null() && !matches!(data["status"].as_str(), Some("ACTIVE" | "ARCHIVED"))
    {
        bail!("Invalid item status");
    }
    Ok(data)
}

fn dataset_list(store: &Store, project: &str, input: &Value) -> Result<Vec<Value>> {
    let query = input["searchQuery"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let prefix = input["pathPrefix"]
        .as_str()
        .unwrap_or_default()
        .trim_matches('/');
    let prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };
    let mut folders = BTreeSet::new();
    let mut rows = Vec::new();
    for mut row in store.resources(project, "datasets")? {
        let name = required(&row, "name")?;
        let Some(relative) = name.strip_prefix(&prefix) else {
            continue;
        };
        if !name.to_lowercase().contains(&query) {
            continue;
        }
        if let Some((section, _)) = relative.split_once('/') {
            let path = format!("{prefix}{section}");
            if folders.insert(path.clone()) {
                rows.push(json!({ "id":path,"name":path,"row_type":"folder","updatedAt":row["updatedAt"] }));
            }
        } else {
            row["row_type"] = json!("dataset");
            rows.push(row);
        }
    }
    Ok(rows)
}

fn items(store: &Store, project: &str, id: &str, input: &Value) -> Result<Vec<Value>> {
    let search = input["searchQuery"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let version = dataset_history::requested(input, "version")?;
    Ok(dataset_history::items_at(store, project, id, version)?
        .into_iter()
        .filter(|row| {
            includes(row, &input["filter"])
                && (search.is_empty() || row.to_string().to_lowercase().contains(&search))
        })
        .collect())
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
    job["errorCount"] = json!(job["failed"].as_u64().unwrap_or_default());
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
