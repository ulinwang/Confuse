pub(crate) mod batch;
pub(crate) mod history;
pub(crate) mod media;
mod repository;
use self::media as dataset_media;
use crate::{
    datasets::history as dataset_history,
    shared::fail,
    shared::query::{includes, paginate},
};
use crate::{resources::string_list, shared::required, store::Store};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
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

pub(crate) fn dataset(store: &Store, project: &str, id: &str) -> Result<Value> {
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
