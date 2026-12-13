use crate::{
    shared::required,
    store::{Store, decode},
};
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

impl Store {
    pub(crate) fn experiment_context(&self, project: &str, trace: &str) -> Result<Value> {
        let entry: Option<String> = self.access(|conn| {
            Ok(conn
                .query_row(
                    "SELECT data FROM resources WHERE project=?1 AND kind='experiment-items'
                 AND json_extract(data,'$.traceId')=?2",
                    params![project, trace],
                    |row| row.get(0),
                )
                .optional()?)
        })?;
        let Some(entry) = entry else {
            return Ok(Value::Null);
        };
        let item: Value = decode(&entry)?;
        let experiment = self
            .resource(project, "experiments", required(&item, "experimentId")?)?
            .unwrap_or_default();
        let metadata = match item.get("datasetItemMetadata") {
            Some(value) => value.clone(),
            None => self
                .resource(project, "dataset-items", required(&item, "datasetItemId")?)?
                .unwrap_or_default()["metadata"]
                .clone(),
        };
        Ok(json!({
            "datasetId": experiment["datasetId"],
            "experimentId": experiment["id"],
            "experimentName": experiment["metadata"]["experiment_name"],
            "expectedOutput": item["expectedOutput"],
            "metadata": metadata,
        }))
    }

    pub(crate) fn delete_experiment(
        tx: &rusqlite::Transaction<'_>,
        project: &str,
        run: &str,
    ) -> Result<()> {
        let running = tx.query_row("SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND
            kind='experiments' AND id=?2 AND json_extract(data,'$.status') IN ('Queued','Running'))",
            params![project,run],|row|row.get::<_,bool>(0))?;
        if running {
            bail!("The experiment is still running");
        }
        tx.execute(
            "DELETE FROM resources WHERE project=?1 AND kind='experiments' AND id=?2",
            params![project, run],
        )?;
        tx.execute("DELETE FROM resources WHERE project=?1 AND kind='experiment-items' AND json_extract(data,'$.experimentId')=?2",
            params![project,run])?;
        Ok(())
    }
}
