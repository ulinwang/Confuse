//! Topic map lifecycle and domain entry points.
mod cluster;
pub(crate) mod maps;
mod processing;
mod queries;
mod selection;
mod setup;

pub use processing::{process, worker};
pub(crate) use queries::names_by_trace;
pub use queries::{public_data, result};
pub use selection::estimate;
pub(crate) use selection::trace_content;

use crate::{
    model::{iso, now_ns, parse_time},
    resources::string_list,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAPS: &str = "topic-maps";
const DAY: i64 = 86_400_000_000_000;
const NANOS: i64 = 1_000_000_000;

pub const FACETS: [(&str, &str, &str); 4] = [
    (
        "intent",
        "Intent",
        "Return a short verb phrase in the user's language naming the goal and specific feature.",
    ),
    (
        "sentiment",
        "Sentiment",
        "Classify only the user's expressed reaction. If there is no reaction, return exactly Neutral with no explanation. Otherwise give one label (Positive, Neutral, Mixed or Negative) followed by a short quote supporting it. Omit the task and the assistant's response.",
    ),
    (
        "outcome",
        "Outcome",
        "Start with completed, partial, unconfirmed or blocked. Give one short clause about the result. A plan alone is unconfirmed.",
    ),
    (
        "issues",
        "Issues",
        "If there is no evidence of a failure, return exactly not_applicable. Report only an explicitly observed error, a user correction of the Agent, or an admitted mistake in this interaction. Missing details, truncated text, unverified success, a plan, or the bug the user asked to fix do not qualify. When unsure return exactly not_applicable. Otherwise name the observed failure in one short phrase in the user's language.",
    ),
];

pub fn facets() -> Vec<Value> {
    FACETS.iter().map(|(id,name,description)|json!({"id":id,"name":name,"description":description,"isBuiltIn":true,"active":true})).collect()
}

// Editing a built-in prompt keeps its ID and isBuiltIn flag, but increments
// the version. Only these original prompts specify fixed label sets.
fn grouped_by_label(definition: &Value) -> bool {
    matches!(definition["id"].as_str(), Some("sentiment" | "outcome"))
        && definition["isBuiltIn"] == true
        && definition["versions"][0]["version"] == 1
}

pub(crate) fn facet_versions(store: &Store, project: &str) -> Result<Vec<Value>> {
    let mut definitions: BTreeMap<String, Value> = FACETS
        .into_iter()
        .map(|(id, name, prompt)| {
            (
                id.to_owned(),
                json!({
                    "id":id,"projectId":project,"name":name,"description":prompt,"isBuiltIn":true,
                    "versions":[{"projectId":project,"facetId":id,"version":1,"prompt":prompt}]
                }),
            )
        })
        .collect();
    for facet in store.resources(project, "topic-facets")? {
        if let Some(id) = facet["id"].as_str() {
            definitions.insert(id.to_owned(), facet);
        }
    }
    Ok(definitions.into_values().collect())
}

pub fn save(store: &Store, project: &str, mut map: Value) -> Result<Value> {
    let name = map["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .context("Enter a map name")?;
    if name.len() > 160 {
        bail!("Map name is too long");
    }
    if !matches!(map["mode"].as_str(), Some("live" | "snapshot")) {
        bail!("Choose a live map or snapshot");
    }
    if map["mode"] == "snapshot" {
        let from = map
            .get("fromTimestamp")
            .and_then(parse_time)
            .context("Choose a start time")?;
        let to = map
            .get("toTimestamp")
            .and_then(parse_time)
            .context("Choose an end time")?;
        if from >= to {
            bail!("Snapshot start must precede its end");
        }
    }
    let dimensions = map
        .get("dimensions")
        .and_then(Value::as_u64)
        .unwrap_or(1024);
    if !(64..=2048).contains(&dimensions) {
        bail!("Choose 64 to 2048 embedding dimensions");
    }
    for key in ["summaryProvider", "embeddingProvider", "namingProvider"] {
        let connection = store.provider(
            project,
            map[key].as_str().with_context(|| format!("Choose {key}"))?,
        )?;
        if key == "embeddingProvider"
            && connection.embedding_model.is_empty()
            && map["embeddingModel"].as_str().is_none_or(str::is_empty)
        {
            bail!("The selected connection needs an embedding model");
        }
    }
    let sample = map.get("sample").and_then(Value::as_u64).unwrap_or(100);
    let readiness = map
        .get("readinessSeconds")
        .and_then(Value::as_u64)
        .unwrap_or(300);
    if sample == 0 || sample > 100 || readiness > 86_400 {
        bail!("Invalid sampling or readiness setting");
    }
    let facet_ids = string_list(&map["facetIds"]);
    let definitions = facet_versions(store, project)?;
    if facet_ids.is_empty()
        || facet_ids
            .iter()
            .any(|id| !definitions.iter().any(|value| value["id"] == id.as_str()))
    {
        bail!("Select at least one project facet");
    }
    map["sample"] = json!(sample);
    map["dimensions"] = json!(dimensions);
    map["readinessSeconds"] = json!(readiness);
    map["status"] = json!("Queued");
    map["enabled"] = json!(true);
    map["refresh"] = json!(true);
    map["nextRunNs"] = json!(0);
    map["error"] = Value::Null;
    map["processingId"] = Value::Null;
    if let Some(id) = map["id"].as_str() {
        return store.transaction(|tx| {
            let mut current = load_map(tx, project, id)?.context("Map not found")?;
            if current["mode"] == "snapshot" {
                bail!("Create a new snapshot to change its selection");
            }
            current
                .as_object_mut()
                .context("Invalid Topics map")?
                .extend(map.as_object().context("Invalid map settings")?.clone());
            update_map(tx, project, id, &mut current)?;
            Ok(current)
        });
    }
    store.put_resource(project, "topic-maps", map)
}

pub fn change(store: &Store, project: &str, id: &str, action: &str) -> Result<Value> {
    store.transaction(|tx| {
        let mut map = load_map(tx, project, id)?.context("Map not found")?;
        match action {
            "pause" if map["mode"] == "live" => {
                map["enabled"] = json!(false);
                map["status"] = json!("Paused");
            }
            "refresh" | "resume" if map["mode"] == "live" || map["status"] == "Failed" => {
                map["enabled"] = json!(true);
                map["status"] = json!("Queued");
                map["refresh"] = json!(true);
                map["nextRunNs"] = json!(0);
            }
            _ => bail!("This action is unavailable for the map"),
        }
        map["processingId"] = Value::Null;
        map["error"] = Value::Null;
        update_map(tx, project, id, &mut map)?;
        Ok(map)
    })
}

fn load_map(tx: &Transaction<'_>, project: &str, id: &str) -> Result<Option<Value>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT data FROM resources WHERE project=?1 AND kind='topic-maps' AND id=?2",
            params![project, id],
            |row| row.get(0),
        )
        .optional()?;
    raw.as_deref().map(decode).transpose()
}

fn update_map(tx: &Transaction<'_>, project: &str, id: &str, map: &mut Value) -> Result<()> {
    map["updatedAt"] = json!(iso(now_ns()));
    tx.execute(
        "UPDATE resources SET name=?3,data=?4 WHERE project=?1 AND kind='topic-maps' AND id=?2",
        params![
            project,
            id,
            map["name"].as_str().unwrap_or_default(),
            map.to_string()
        ],
    )?;
    Ok(())
}

pub fn delete(store: &Store, project: &str, id: &str) -> Result<bool> {
    store.transaction(|tx| {
        tx.execute(
            "DELETE FROM topic_assignments WHERE project=?1 AND map=?2",
            params![project, id],
        )?;
        tx.execute(
            "DELETE FROM resources WHERE project=?1 AND kind IN ('topic-runs','topic-publications')
            AND json_extract(data,'$.mapId')=?2",
            params![project, id],
        )?;
        Ok(tx.execute(
            "DELETE FROM resources WHERE project=?1 AND kind='topic-maps' AND id=?2",
            params![project, id],
        )? > 0)
    })
}
