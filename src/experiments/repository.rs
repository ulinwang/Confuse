use crate::{
    model::Observation,
    resources::read_resource,
    shared::required,
    store::{Store, decode},
};
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

impl Store {
    pub(crate) fn experiment_context(
        &self,
        project: &str,
        observation: &Observation,
    ) -> Result<Value> {
        self.access(|conn| Self::experiment_context_on(conn, project, observation))
    }

    pub(crate) fn experiment_context_on(
        conn: &rusqlite::Connection,
        project: &str,
        observation: &Observation,
    ) -> Result<Value> {
        // SDK items can pin a particular observation. Prefer that exact
        // binding over a trace-wide reference, never a sibling's reference.
        let entry: Option<String> = conn
            .query_row(
                "SELECT data FROM resources WHERE project=?1 AND kind='experiment-items'
                 AND json_extract(data,'$.traceId')=?2
                 AND (data->>'$.observationId'=?3 OR data->>'$.observationId' IS NULL)
                 AND json_type(data,'$.experimentId')='text'
                 ORDER BY data->>'$.observationId' IS NULL, created_ns DESC, id LIMIT 1",
                params![project, observation.trace_id, observation.id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(entry) = entry else {
            return Ok(Value::Null);
        };
        let item: Value = decode(&entry)?;
        let experiment = read_resource(
            conn,
            project,
            "experiments",
            required(&item, "experimentId")?,
        )?
        .unwrap_or_default();
        let metadata = match (
            item.get("datasetItemMetadata"),
            item["datasetItemId"].as_str(),
        ) {
            (Some(value), _) => value.clone(),
            (None, Some(id)) => read_resource(conn, project, "dataset-items", id)?
                .unwrap_or_default()["metadata"]
                .clone(),
            _ => Value::Null,
        };
        Ok(json!({
            "itemId": item["id"],
            "isRoot": item["observationId"].is_string() || observation.parent_id.is_none(),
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
