use crate::{resources::string_list, shared::required, skills, store::Store};
use crate::{
    shared::fail,
    shared::query::includes,
    versions::{delete_version, labeled, values},
};
use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let result = match name {
        "skills.createVersion" => skills::manifest(
            crate::versions::create(store, project, "skills", input)?,
            false,
        ),
        "skills.byName" => {
            let row = store
                .versioned(
                    project,
                    "skills",
                    required(input, "name")?,
                    input["version"].as_i64(),
                    input["label"].as_str(),
                )?
                .ok_or_else(|| fail("NOT_FOUND", "Skill version not found"))?;
            skills::manifest(row, input["includeContent"] == true)
        }
        "skills.fileContents" => {
            let hashes = if let Some(hashes) = input["sha256Hashes"].as_str() {
                hashes.to_owned()
            } else {
                string_list(&input["sha256Hashes"]).join(",")
            };
            json!({ "data": skills::contents(store, project, &hashes)? })
        }
        "skills.all" => {
            let query = input["query"]
                .as_str()
                .or(input["searchQuery"].as_str())
                .unwrap_or_default()
                .to_lowercase();
            let name = input["name"].as_str();
            let rows = skills::versions(store, project)?
                .into_iter()
                .filter(|row| {
                    name.is_none_or(|name| row["name"] == name)
                        && includes(row, &input["filter"])
                        && (query.is_empty()
                            || row["name"]
                                .as_str()
                                .is_some_and(|name| name.to_lowercase().contains(&query)))
                })
                .collect::<Vec<_>>();
            let count = rows.len();
            let limit = input["limit"].as_u64().unwrap_or(50).clamp(1, 100) as usize;
            let page = input["page"].as_u64().unwrap_or(1).max(1) as usize;
            let offset = page.saturating_sub(1).saturating_mul(limit);
            let data = rows
                .into_iter()
                .skip(offset)
                .take(limit)
                .collect::<Vec<_>>();
            json!({ "data": data, "meta": {"page":page,"limit":limit,"totalItems":count,
                "totalPages":count.div_ceil(limit),"hasNextPage":count>offset.saturating_add(limit)} })
        }
        "skills.filterOptions" => {
            let rows = skills::versions(store, project)?;
            json!({ "labels": labeled(values(&rows, "labels")), "tags": labeled(values(&rows, "tags")) })
        }
        "skills.skillVersions" => {
            let name = required(input, "name")?;
            let cursor = input["cursor"].as_i64().unwrap_or(i64::MAX);
            let limit = input["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
            let mut items: Vec<_> = store
                .resources(project, "skills")?
                .into_iter()
                .filter(|row| {
                    row["name"] == name && row["version"].as_i64().is_some_and(|v| v < cursor)
                })
                .map(|row| skills::manifest(row, false))
                .collect();
            items.sort_by_key(|item| std::cmp::Reverse(item["version"].as_i64()));
            let next = (items.len() > limit).then(|| items[limit - 1]["version"].clone());
            items.truncate(limit);
            json!({ "items": items, "nextCursor": next })
        }
        "skills.setLabels" => skills::manifest(
            store.set_version_labels(
                project,
                "skills",
                required(input, "name")?,
                input["version"]
                    .as_i64()
                    .context("Skill version is required")?,
                &string_list(&input["labels"]),
            )?,
            false,
        ),
        "skills.setTags" => skills::manifest(
            skills::update_tags(
                store,
                project,
                required(input, "name")?,
                string_list(&input["tags"]),
            )?,
            false,
        ),
        "skills.deleteVersion" => {
            let row = store
                .versioned(
                    project,
                    "skills",
                    required(input, "name")?,
                    Some(
                        input["version"]
                            .as_i64()
                            .context("Skill version is required")?,
                    ),
                    None,
                )?
                .ok_or_else(|| fail("NOT_FOUND", "Skill version not found"))?;
            if !delete_version(store, project, "skills", required(&row, "id")?)? {
                return Err(fail("NOT_FOUND", "Skill version not found"));
            }
            json!({ "deleted": true })
        }
        "skills.deleteSkill" => {
            let name = required(input, "name")?;
            let changed = store.access(|conn| {
                Ok(conn.execute(
                    "DELETE FROM resources WHERE project=?1 AND kind='skills' AND name=?2",
                    params![project, name],
                )?)
            })?;
            if changed == 0 {
                return Err(fail("NOT_FOUND", "Skill not found"));
            }
            json!({ "deleted": true })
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
