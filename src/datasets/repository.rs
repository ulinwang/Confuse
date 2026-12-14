use crate::store::{Store, decode};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

impl Store {
    pub(crate) fn prepare_dataset_resource(
        tx: &Transaction<'_>,
        project: &str,
        kind: &str,
        value: &mut Value,
    ) -> Result<()> {
        let object = value.as_object_mut().context("Expected a JSON object")?;
        if kind == "datasets" {
            if object
                .get("name")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                bail!("Dataset name is required");
            }
            object.entry("metadata").or_insert(Value::Null);
            object.entry("description").or_insert(Value::Null);
        }
        if kind == "dataset-items" {
            let dataset = object
                .get("datasetId")
                .and_then(Value::as_str)
                .or_else(|| object.get("datasetName").and_then(Value::as_str))
                .context("Choose a dataset")?;
            let existing: Option<String> = tx.query_row(
                "SELECT data FROM resources WHERE project=?1 AND kind='datasets' AND (id=?2 OR name=?2)
                 ORDER BY id=?2 DESC LIMIT 1",
                params![project, dataset], |row| row.get(0),
            ).optional()?;
            let existing: Value = decode(existing.as_deref().context("Dataset not found")?)?;
            object.insert("datasetId".to_owned(), existing["id"].clone());
            object.insert("datasetName".to_owned(), existing["name"].clone());
            if object.get("status").is_none_or(Value::is_null) {
                object.insert("status".to_owned(), json!("ACTIVE"));
            }
            object.entry("mediaReferences").or_insert(json!([]));
            for key in [
                "input",
                "expectedOutput",
                "metadata",
                "sourceTraceId",
                "sourceObservationId",
            ] {
                object.entry(key).or_insert(Value::Null);
            }
            super::media::check_references(tx, project, value)?;
        }
        Ok(())
    }

    pub(crate) fn delete_dataset(
        tx: &rusqlite::Transaction<'_>,
        project: &str,
        dataset: &str,
    ) -> Result<bool> {
        let mut query = tx.prepare(
            "SELECT id FROM resources
            WHERE project=?1 AND kind='experiments' AND json_extract(data,'$.datasetId')=?2",
        )?;
        let runs = query
            .query_map(params![project, dataset], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for run in runs {
            Self::delete_experiment(tx, project, &run)?;
        }
        let changed = tx.execute(
            "DELETE FROM resources WHERE project=?1 AND kind='datasets' AND id=?2",
            params![project, dataset],
        )?;
        tx.execute("DELETE FROM resources WHERE project=?1 AND kind='dataset-items' AND json_extract(data,'$.datasetId')=?2",
            params![project,dataset])?;
        Ok(changed > 0)
    }
}
