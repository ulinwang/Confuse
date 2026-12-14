use crate::{
    model::{iso, now_ns},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

pub const KINDS: &[&str] = &[
    "prompts",
    "skills",
    "datasets",
    "dataset-items",
    "experiments",
    "experiment-items",
    "evaluators",
    "evaluator-versions",
    "evaluator-settings",
    "evaluation-rules",
    "evaluation-backfills",
    "evaluation-errors",
    "evaluation-runs",
    "annotation-queues",
    "annotation-items",
    "session-views",
    "comments",
    "models",
    "organization-models",
    "llm-connections",
    crate::providers::ORGANIZATION_CONNECTIONS,
    crate::providers::GATEWAY_CONNECTIONS,
    "gateway-budgets",
    "llm-schemas",
    "llm-tools",
    "score-configs",
    "dashboards",
    "dashboard-widgets",
    "alerts",
    "exports",
    "batch-exports",
    "batch-actions",
    "table-view-presets",
    "topic-maps",
    "topic-facets",
    "topic-cost-estimates",
    "topic-runs",
    "topic-publications",
];

impl Store {
    pub fn resources(&self, project: &str, kind: &str) -> Result<Vec<Value>> {
        validate_kind(kind)?;
        self.access(|conn| read_resources(conn, project, kind))
    }

    pub fn resource(&self, project: &str, kind: &str, id: &str) -> Result<Option<Value>> {
        self.access(|conn| read_resource(conn, project, kind, id))
    }

    pub fn put_resource(&self, project: &str, kind: &str, data: Value) -> Result<Value> {
        validate_kind(kind)?;
        if matches!(kind, "prompts" | "skills") {
            return self.transaction(|tx| Self::write_version(tx, project, kind, data));
        }
        self.transaction(|tx| Self::write_resource(tx, project, kind, data))
    }

    pub(crate) fn write_resource(
        tx: &rusqlite::Transaction<'_>,
        project: &str,
        kind: &str,
        mut data: Value,
    ) -> Result<Value> {
        let fields = data.as_object_mut().context("Expected a JSON object")?;
        let id = fields
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let raw: Option<String> = tx
            .query_row(
                "SELECT data FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
                params![project, kind, id],
                |row| row.get(0),
            )
            .optional()?;
        let mut value = raw
            .as_deref()
            .map(decode::<Value>)
            .transpose()?
            .unwrap_or_else(|| json!({}));
        let object = value.as_object_mut().context("Resource is invalid")?;
        object.extend(std::mem::take(fields));
        let now = now_ns();
        object.insert("id".to_owned(), json!(id));
        object.insert("projectId".to_owned(), json!(project));
        object.insert("updatedAt".to_owned(), json!(iso(now)));
        object.entry("createdAt").or_insert(json!(iso(now)));
        if matches!(kind, "datasets" | "dataset-items") {
            Self::prepare_dataset_resource(tx, project, kind, &mut value)?;
        }
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        tx.execute(
            "INSERT INTO resources(project,kind,id,name,created_ns,data) VALUES(?1,?2,?3,?4,?5,?6)
            ON CONFLICT(project,kind,id) DO UPDATE SET name=excluded.name,data=excluded.data",
            params![project, kind, id, name, now, serde_json::to_string(&value)?],
        )?;
        crate::plugins::revoke_stale_grants(tx, project, kind)?;
        Ok(value)
    }

    pub fn delete_resource(&self, project: &str, kind: &str, id: &str) -> Result<bool> {
        validate_kind(kind)?;
        if kind == "datasets" {
            if let Some(row) = self.resource(project, kind, id)? {
                let id = row["id"].as_str().context("Dataset has no ID")?;
                return self.transaction(|tx| Self::delete_dataset(tx, project, id));
            }
            return Ok(false);
        }
        self.transaction(|tx| {
            let changed = tx.execute(
                "DELETE FROM resources WHERE project=?1 AND kind=?2 AND (id=?3 OR name=?3)",
                params![project, kind, id],
            )? > 0;
            crate::plugins::revoke_stale_grants(tx, project, kind)?;
            Ok(changed)
        })
    }
}

pub(crate) fn read_resource(
    conn: &Connection,
    project: &str,
    kind: &str,
    id: &str,
) -> Result<Option<Value>> {
    validate_kind(kind)?;
    let row: Option<String> = conn
        .query_row(
            "SELECT data FROM resources WHERE project=?1 AND kind=?2 AND (id=?3 OR name=?3)
             ORDER BY id=?3 DESC,created_ns DESC LIMIT 1",
            params![project, kind, id],
            |row| row.get(0),
        )
        .optional()?;
    row.map(|value| decode(&value)).transpose()
}

pub(crate) fn read_resources(conn: &Connection, project: &str, kind: &str) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT data FROM resources WHERE project=?1 AND kind=?2 ORDER BY created_ns DESC,id",
    )?;
    stmt.query_map(params![project, kind], |row| row.get::<_, String>(0))?
        .map(|row| decode(&row?))
        .collect()
}

pub fn matches_filters(value: &Value, filters: &Value) -> bool {
    filters.as_array().is_none_or(|conditions| {
        conditions.iter().all(|filter| {
            let column = filter["column"].as_str().unwrap_or_default();
            let compare = &filter["value"];
            let field = &value[column];
            let text = field.as_str().unwrap_or_default().to_lowercase();
            match filter["operator"].as_str().unwrap_or("=") {
                "=" | "is" => field == compare,
                "!=" | "is not" => field != compare,
                "is null" => field.is_null(),
                "is not null" => !field.is_null(),
                "contains" => text.contains(&compare.as_str().unwrap_or_default().to_lowercase()),
                "does not contain" => {
                    !text.contains(&compare.as_str().unwrap_or_default().to_lowercase())
                }
                "any of" | "in" => compare.as_array().is_some_and(|list| list.contains(field)),
                "none of" => compare.as_array().is_some_and(|list| !list.contains(field)),
                ">" => field
                    .as_f64()
                    .zip(compare.as_f64())
                    .is_some_and(|(a, b)| a > b),
                ">=" => field
                    .as_f64()
                    .zip(compare.as_f64())
                    .is_some_and(|(a, b)| a >= b),
                "<" => field
                    .as_f64()
                    .zip(compare.as_f64())
                    .is_some_and(|(a, b)| a < b),
                "<=" => field
                    .as_f64()
                    .zip(compare.as_f64())
                    .is_some_and(|(a, b)| a <= b),
                _ => false,
            }
        })
    })
}

pub fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

pub(crate) fn validate_kind(kind: &str) -> Result<()> {
    if !KINDS.contains(&kind) {
        bail!("Unknown workspace resource");
    }
    Ok(())
}
