use crate::{
    model::{iso, now_ns},
    resources::{read_resources, string_list},
    shared::required,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

pub(crate) fn values(rows: &[Value], field: &str) -> Vec<String> {
    let mut distinct = BTreeSet::new();
    for row in rows {
        if let Some(value) = row[field].as_str() {
            distinct.insert(value.to_owned());
        } else {
            distinct.extend(string_list(&row[field]));
        }
    }
    distinct.into_iter().take(1_000).collect()
}

pub(crate) fn labeled(values: Vec<String>) -> Vec<Value> {
    values
        .into_iter()
        .map(|value| json!({ "value": value }))
        .collect()
}

pub(crate) fn delete_version(store: &Store, project: &str, kind: &str, id: &str) -> Result<bool> {
    let Some(row) = store.resource(project, kind, id)? else {
        return Ok(false);
    };
    let name = required(&row, "name")?;
    let latest = string_list(&row["labels"])
        .iter()
        .any(|label| label == "latest");
    store.transaction(|tx| {
        let removed = tx.execute("DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3", params![project, kind, id])? > 0;
        if removed && latest {
            tx.execute(
                "UPDATE resources SET data=json_insert(data,'$.labels[#]','latest') WHERE project=?1 AND kind=?2
                 AND id=(SELECT id FROM resources WHERE project=?1 AND kind=?2 AND name=?3
                         ORDER BY CAST(json_extract(data,'$.version') AS INTEGER) DESC LIMIT 1)",
                params![project, kind, name],
            )?;
        }
        Ok(removed)
    })
}

pub(crate) fn create(store: &Store, project: &str, kind: &str, input: &Value) -> Result<Value> {
    let mut data = input.clone();
    data["createdBy"] = json!("confuse-local");
    if let Some(obj) = data.as_object_mut() {
        obj.remove("id");
    }
    store.put_resource(project, kind, data)
}

impl Store {
    pub fn versioned(
        &self,
        project: &str,
        kind: &str,
        name: &str,
        version: Option<i64>,
        label: Option<&str>,
    ) -> Result<Option<Value>> {
        crate::resources::validate_kind(kind)?;
        let label = label.or_else(|| version.is_none().then_some("production"));
        self.access(|conn| {
            let row: Option<String> = conn
                .query_row(
                    "SELECT data FROM resources WHERE project=?1 AND kind=?2 AND name=?3
                AND (?4 IS NULL OR json_extract(data,'$.version')=?4) AND (?5 IS NULL OR EXISTS(
                    SELECT 1 FROM json_each(resources.data, '$.labels') WHERE value=?5))
                ORDER BY json_extract(data,'$.version') DESC LIMIT 1",
                    params![project, kind, name, version, label],
                    |r| r.get(0),
                )
                .optional()?;
            row.map(|data| decode(&data)).transpose()
        })
    }

    pub fn set_version_labels(
        &self,
        project: &str,
        kind: &str,
        name: &str,
        version: i64,
        labels: &[String],
    ) -> Result<Value> {
        if !matches!(kind, "prompts" | "skills") {
            bail!("Only prompts and skills have version labels");
        }
        self.transaction(|tx| {
            let mut rows = tx.prepare(
                "SELECT id,data FROM resources WHERE project=?1 AND kind=?2 AND name=?3",
            )?;
            let existing = rows
                .query_map(params![project, kind, name], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut selected = None;
            for (id, raw) in existing {
                let mut item: Value = decode(&raw)?;
                if item["version"] == version {
                    let mut next = string_list(&item["labels"]);
                    if kind == "skills" {
                        next.retain(|label| label == "latest");
                    }
                    for label in labels {
                        if !next.contains(label) {
                            next.push(label.clone());
                        }
                    }
                    item["labels"] = json!(next);
                    selected = Some(item.clone());
                } else {
                    let mut previous = string_list(&item["labels"]);
                    previous.retain(|label| !labels.contains(label));
                    item["labels"] = json!(previous);
                }
                tx.execute(
                    "UPDATE resources SET data=?4 WHERE project=?1 AND kind=?2 AND id=?3",
                    params![project, kind, id, serde_json::to_string(&item)?],
                )?;
            }
            selected.context("Version not found")
        })
    }

    pub(crate) fn write_version(
        tx: &Transaction<'_>,
        project: &str,
        kind: &str,
        mut value: Value,
    ) -> Result<Value> {
        if kind == "skills" {
            crate::skills::normalize(project, &read_resources(tx, project, kind)?, &mut value)?;
        }
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .context("Enter a name")?
            .to_owned();
        if kind == "prompts" && !(value["prompt"].is_string() || value["prompt"].is_array()) {
            bail!("Provide a text or chat prompt");
        }
        if kind == "skills" && !(value["content"].is_string() || value["files"].is_array()) {
            bail!("Provide skill content or files");
        }
        let mut labels = string_list(&value["labels"]);
        labels.sort();
        labels.dedup();
        let now = now_ns();
        let mut stmt =
            tx.prepare("SELECT id,data FROM resources WHERE project=?1 AND kind=?2 AND name=?3")?;
        let existing = stmt
            .query_map(params![project, kind, name], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut version = 0;
        for (id, data) in existing {
            let mut item: Value = decode(&data)?;
            version = version.max(item["version"].as_i64().unwrap_or(0));
            let mut previous = string_list(&item["labels"]);
            previous.retain(|label| !labels.contains(label) && label != "latest");
            item["labels"] = json!(previous);
            tx.execute(
                "UPDATE resources SET data=?4 WHERE project=?1 AND kind=?2 AND id=?3",
                params![project, kind, id, serde_json::to_string(&item)?],
            )?;
        }
        if !labels.iter().any(|label| label == "latest") {
            labels.push("latest".to_owned());
        }
        let id = Uuid::new_v4().to_string();
        value["id"] = json!(id);
        value["version"] = json!(version + 1);
        value["labels"] = json!(labels);
        value["tags"] = json!(string_list(&value["tags"]));
        value["createdAt"] = json!(iso(now));
        value["updatedAt"] = json!(iso(now));
        value["projectId"] = json!(project);
        if kind == "prompts" {
            value["type"] = json!(if value["prompt"].is_array() {
                "chat"
            } else {
                "text"
            });
            if value["config"].is_null() {
                value["config"] = json!({});
            }
        }
        tx.execute(
            "INSERT INTO resources(project,kind,id,name,created_ns,data) VALUES(?1,?2,?3,?4,?5,?6)",
            params![project, kind, id, name, now, serde_json::to_string(&value)?],
        )?;
        Ok(value)
    }
}
