mod metrics;
use crate::{
    model::{iso, now_ns, parse_time},
    resources::string_list,
    shared::required,
    store::Store,
};
use crate::{
    shared::fail,
    shared::query::{includes, paginate},
    versions::{delete_version, labeled, values},
};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let result = match name {
        "prompts.hasAny" => json!(!store.resources(project, "prompts")?.is_empty()),
        "prompts.allPromptMeta" => {
            let mut rows = store.resources(project, "prompts")?;
            rows.sort_by_key(|row| std::cmp::Reverse(row["version"].as_i64()));
            json!(rows.into_iter().map(|row| json!({
                "id":row["id"],"name":row["name"],"version":row["version"],"prompt":row["prompt"],
                "type":row["type"],"config":row["config"],"labels":row["labels"],
            })).collect::<Vec<_>>())
        }
        "prompts.byId" => store
            .resource(project, "prompts", required(input, "id")?)?
            .unwrap_or(Value::Null),
        "prompts.resolvePromptGraph" => {
            let id = required(input, "promptId")?;
            let parent = store
                .resource(project, "prompts", id)?
                .filter(|row| row["id"] == id)
                .ok_or_else(|| fail("NOT_FOUND", "Prompt version not found"))?;
            let mut graph = PromptGraph {
                root_name: required(&parent, "name")?,
                active: BTreeSet::new(),
                dependencies: BTreeMap::new(),
                visited: 0,
                size: 0,
            };
            let replacement = resolve_prompt(store, project, &parent, &mut graph, 0)?;
            json!({"resolvedPrompt":replacement,"graph":(!graph.dependencies.is_empty()).then(||json!({
                "root":prompt_ref(&parent),"dependencies":graph.dependencies,
            }))})
        }
        "prompts.metrics" => {
            let names = string_list(&input["promptNames"]);
            if names.len() > 50 {
                bail!("Choose up to 50 prompts");
            }
            let mut counts = BTreeMap::new();
            let from = parse_time(&input["fromTimestamp"]);
            let to = parse_time(&input["toTimestamp"]);
            for obs in store
                .observations(project, None, None, i64::MAX as usize, 0)?
                .0
            {
                if let Some(name) = obs.prompt_name.filter(|name| names.contains(name))
                    && from.is_none_or(|from| obs.start_ns >= from)
                    && to.is_none_or(|to| obs.start_ns < to)
                {
                    *counts.entry(name).or_insert(0_u64) += 1;
                }
            }
            json!(
                counts
                    .into_iter()
                    .map(|(name, count)| json!({"promptName":name,"observationCount":count}))
                    .collect::<Vec<_>>()
            )
        }
        "prompts.all" | "prompts.count" => {
            let rows = store.resources(project, "prompts")?;
            let rows = prompt_list(rows, input)?;
            let total = rows.len();
            if name == "prompts.count" {
                json!({ "totalCount": total })
            } else {
                json!({ "prompts": paginate(rows, input)?, "totalCount": total })
            }
        }
        "prompts.versionMetrics" => metrics::version_metrics(store, project, input)?,
        "prompts.updateTags" => {
            let name = required(input, "name")?;
            let tags = input["tags"]
                .as_array()
                .filter(|tags| tags.iter().all(Value::is_string))
                .context("Provide prompt tags")?;
            store.access(|db| {
                db.execute(
                    "UPDATE resources SET data=json_set(data,'$.tags',json(?3),'$.updatedAt',?4)
                    WHERE project=?1 AND kind='prompts' AND name=?2",
                    params![project, name, serde_json::to_string(tags)?, iso(now_ns())],
                )?;
                Ok(Value::Null)
            })?
        }
        "prompts.allVersions" => {
            let name = input["name"].as_str().context("Prompt name is required")?;
            let mut rows: Vec<_> = store
                .resources(project, "prompts")?
                .into_iter()
                .filter(|item| item["name"] == name)
                .map(|mut item| {
                    item["creator"] = json!(if item["createdBy"] == "API" {
                        "API"
                    } else {
                        "Local"
                    });
                    item
                })
                .collect();
            rows.sort_by_key(|item| std::cmp::Reverse(item["version"].as_i64()));
            let total = rows.len();
            if input["limit"].is_number() {
                rows = paginate(rows, input)?;
            }
            let comments = if input["includeCommentCounts"] == true {
                let ids: BTreeSet<_> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
                let comments = store
                    .resources(project, "comments")?
                    .into_iter()
                    .filter(|row| {
                        row["objectType"] == "PROMPT"
                            && row["objectId"].as_str().is_some_and(|id| ids.contains(id))
                    })
                    .collect::<Vec<_>>();
                crate::comments::counts(&comments)
            } else {
                json!([])
            };
            json!({ "promptVersions": rows, "totalCount": total, "commentCounts": comments })
        }
        "prompts.filterOptions" => {
            let rows = store.resources(project, "prompts")?;
            json!({ "name": labeled(values(&rows, "name")), "labels": labeled(values(&rows, "labels")),
                "tags": labeled(values(&rows, "tags")) })
        }
        "prompts.allLabels" => json!(values(&store.resources(project, "prompts")?, "labels")),
        "prompts.allNames" => {
            let mut names = BTreeMap::new();
            for row in store.resources(project, "prompts")? {
                if input["type"]
                    .as_str()
                    .is_some_and(|kind| row["type"] != kind)
                {
                    continue;
                }
                let name = required(&row, "name")?.to_owned();
                let id = row["id"].clone();
                names
                    .entry(name.clone())
                    .or_insert(json!({ "id": id, "name": name }));
            }
            json!(names.into_values().take(1_000).collect::<Vec<_>>())
        }
        "prompts.getPromptLinkOptions" => {
            let mut names = BTreeMap::<String, (BTreeSet<i64>, BTreeSet<String>)>::new();
            for item in store
                .resources(project, "prompts")?
                .into_iter()
                .filter(|row| row["type"] == "text")
            {
                let entry = names
                    .entry(required(&item, "name")?.to_owned())
                    .or_default();
                if let Some(version) = item["version"].as_i64() {
                    entry.0.insert(version);
                }
                entry.1.extend(string_list(&item["labels"]));
            }
            json!(
                names
                    .into_iter()
                    .map(|(name, (versions, labels))| json!({
                        "name": name, "versions": versions, "labels": labels
                    }))
                    .collect::<Vec<_>>()
            )
        }
        "prompts.create" => {
            validate_prompt_name(required(input, "name")?)?;
            crate::versions::create(store, project, "prompts", input)?
        }
        "prompts.setLabels" => {
            let row = store
                .resource(project, "prompts", required(input, "promptId")?)?
                .ok_or_else(|| fail("NOT_FOUND", "Prompt version not found"))?;
            store.set_version_labels(
                project,
                "prompts",
                required(&row, "name")?,
                row["version"].as_i64().context("Missing prompt version")?,
                &string_list(&input["labels"]),
            )?
        }
        "prompts.getProtectedLabels" => json!([]),
        "prompts.deleteVersion" => {
            let id = input["promptVersionId"]
                .as_str()
                .or(input["promptId"].as_str())
                .or_else(|| input["id"].as_str())
                .context("Prompt version ID is required")?;
            if !delete_version(store, project, "prompts", id)? {
                return Err(fail("NOT_FOUND", "Prompt version not found"));
            }
            json!({ "success": true })
        }
        "prompts.duplicatePrompt" => {
            let original = store
                .resource(project, "prompts", required(input, "promptId")?)?
                .ok_or_else(|| fail("NOT_FOUND", "Prompt version not found"))?;
            let new_name = required(input, "name")?;
            validate_prompt_name(new_name)?;
            if store
                .versioned(project, "prompts", new_name, None, Some("latest"))?
                .is_some()
            {
                return Err(fail("CONFLICT", "Prompt name already exists"));
            }
            let mut versions = if input["isSingleVersion"] == true {
                vec![original]
            } else {
                store
                    .resources(project, "prompts")?
                    .into_iter()
                    .filter(|row| row["name"] == original["name"])
                    .collect()
            };
            versions.sort_by_key(|row| row["version"].as_i64());
            let mut latest = Value::Null;
            for mut row in versions {
                row["name"] = json!(new_name);
                row["labels"] = json!([]);
                row["createdBy"] = json!("confuse-local");
                if let Some(fields) = row.as_object_mut() {
                    fields.remove("id");
                }
                latest = store.put_resource(project, "prompts", row)?;
            }
            latest
        }
        "prompts.delete" => delete_prompts(store, project, input)?,
        _ => {
            return Err(fail(
                "NOT_IMPLEMENTED",
                format!("Workspace procedure is unavailable: {name}"),
            ));
        }
    };
    Ok(result)
}

fn prompt_list(rows: Vec<Value>, input: &Value) -> Result<Vec<Value>> {
    let query = input["searchQuery"].as_str().unwrap_or("").to_lowercase();
    let folder = input["pathPrefix"].as_str().unwrap_or("").trim_matches('/');
    let prefix = if folder.is_empty() {
        String::new()
    } else {
        format!("{folder}/")
    };
    let mut records = BTreeMap::<String, Value>::new();
    for mut row in rows {
        let name = required(&row, "name")?.to_owned();
        let Some(relative) = name.strip_prefix(&prefix) else {
            continue;
        };
        if !includes(&row, &input["filter"])
            || !(query.is_empty()
                || name.to_lowercase().contains(&query)
                || row["tags"].to_string().to_lowercase().contains(&query)
                || row["prompt"].to_string().to_lowercase().contains(&query))
        {
            continue;
        }
        if let Some((section, _)) = relative.split_once('/') {
            let path = format!("{prefix}{section}");
            records.entry(path.clone()).or_insert_with(|| {
                json!({
                    "id": path, "name": path, "row_type": "folder", "labels": [], "tags": [],
                    "createdAt": row["createdAt"], "updatedAt": row["updatedAt"],
                })
            });
        } else {
            if records
                .get(&name)
                .is_some_and(|prior| prior["version"].as_i64() >= row["version"].as_i64())
            {
                continue;
            }
            row["row_type"] = json!("prompt");
            records.insert(name, row);
        }
    }
    Ok(records.into_values().collect())
}

// Scan the template once. Text inserted from a dataset must never be
// interpreted as a second template, even when it contains {{braces}}.
pub(crate) fn substitute<'a>(template: &str, get: impl Fn(&str) -> Option<&'a Value>) -> String {
    let mut remaining = template;
    let mut text = String::new();
    while let Some((literal, rest)) = remaining.split_once("{{") {
        text.push_str(literal);
        let Some((key, tail)) = rest.split_once("}}") else {
            text.push_str("{{");
            remaining = rest;
            break;
        };
        if let Some(field) = get(key.trim()) {
            if let Some(string) = field.as_str() {
                text.push_str(string);
            } else {
                text.push_str(&field.to_string());
            }
        } else {
            text.push_str("{{");
            text.push_str(key);
            text.push_str("}}");
        }
        remaining = tail;
    }
    text.push_str(remaining);
    text
}

pub(crate) fn render_messages(prompt: &Value, variables: &Value) -> Result<Vec<Value>> {
    let render = |text: &str| substitute(text, |key| variables.get(key));
    if let Some(text) = prompt.as_str() {
        let content = render(text);
        if content.trim().is_empty() {
            bail!("Enter a prompt");
        }
        return Ok(vec![json!({"role":"user","content":content})]);
    }
    let chat = prompt
        .as_array()
        .filter(|items| !items.is_empty())
        .context("Provide a text or chat prompt")?;
    chat.iter()
        .map(|message| {
            let role = match message["role"].as_str() {
                Some("developer" | "system") => "system",
                Some("user") => "user",
                Some("model" | "assistant") => "assistant",
                _ => bail!("This prompt requires an unsupported message type"),
            };
            let content = message["content"]
                .as_str()
                .context("Prompt messages must contain text")?;
            Ok(json!({"role":role,"content":render(content)}))
        })
        .collect()
}

fn validate_prompt_name(name: &str) -> Result<()> {
    if name.len() > 512
        || name.contains(['<', '>', '\0'])
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        bail!("Invalid prompt name");
    }
    Ok(())
}

const PROMPT_REFERENCE: &str = "@@@langfusePrompt:name=";

struct PromptGraph<'a> {
    root_name: &'a str,
    active: BTreeSet<String>,
    dependencies: BTreeMap<String, Vec<Value>>,
    visited: usize,
    size: usize,
}

fn prompt_ref(prompt: &Value) -> Value {
    json!({"id":prompt["id"],"name":prompt["name"],"version":prompt["version"]})
}

fn resolve_prompt(
    store: &Store,
    project: &str,
    prompt: &Value,
    graph: &mut PromptGraph<'_>,
    depth: usize,
) -> Result<Value> {
    let id = required(prompt, "id")?;
    graph.visited += 1;
    if depth >= 5 || graph.visited > 500 {
        return Err(fail(
            "CONFLICT",
            "Prompt dependencies exceed the resolution limit",
        ));
    }
    if (depth > 0 && prompt["name"] == graph.root_name) || !graph.active.insert(id.to_owned()) {
        return Err(fail("CONFLICT", "Circular prompt dependency"));
    }
    let mut resolved = prompt["prompt"].clone();
    resolve_fields(store, project, &mut resolved, id, graph, depth)?;
    graph.active.remove(id);
    Ok(resolved)
}

fn resolve_fields(
    store: &Store,
    project: &str,
    value: &mut Value,
    parent: &str,
    graph: &mut PromptGraph<'_>,
    depth: usize,
) -> Result<()> {
    match value {
        Value::String(text) => {
            let mut result = String::new();
            let mut remaining = text.as_str();
            while let Some((before, tail)) = remaining.split_once(PROMPT_REFERENCE) {
                result.push_str(before);
                let Some((reference, after)) = tail.split_once("@@@") else {
                    result.push_str(PROMPT_REFERENCE);
                    remaining = tail;
                    break;
                };
                remaining = after;
                let Some((name, target)) = reference.rsplit_once('|') else {
                    result.push_str(PROMPT_REFERENCE);
                    result.push_str(reference);
                    result.push_str("@@@");
                    continue;
                };
                let version = target
                    .strip_prefix("version=")
                    .and_then(|version| version.parse::<i64>().ok());
                let label = target.strip_prefix("label=");
                if version.is_none() && label.is_none() {
                    bail!("Invalid prompt dependency");
                }
                let child = store
                    .versioned(project, "prompts", name, version, label)?
                    .ok_or_else(|| {
                        fail(
                            "CONFLICT",
                            format!("Prompt dependency {name} was not found"),
                        )
                    })?;
                let edge = prompt_ref(&child);
                let edges = graph.dependencies.entry(parent.to_owned()).or_default();
                if !edges.contains(&edge) {
                    edges.push(edge);
                }
                let resolved = resolve_prompt(store, project, &child, graph, depth + 1)?;
                result.push_str(
                    resolved
                        .as_str()
                        .ok_or_else(|| fail("CONFLICT", "A prompt dependency must contain text"))?,
                );
            }
            result.push_str(remaining);
            graph.size = graph.size.saturating_add(result.len());
            if graph.size > 10_000_000 {
                return Err(fail("CONFLICT", "Resolved prompt exceeds the size limit"));
            }
            *text = result;
        }
        Value::Array(values) => {
            for value in values {
                resolve_fields(store, project, value, parent, graph, depth)?;
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                resolve_fields(store, project, value, parent, graph, depth)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn delete_prompts(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let name = input["promptName"].as_str().filter(|name| !name.is_empty());
    let path = input["pathPrefix"]
        .as_str()
        .filter(|path| !path.is_empty())
        .map(|path| format!("{}/", path.trim_end_matches('/')));
    if name.is_none() && path.is_none() {
        bail!("Choose a prompt or folder");
    }
    let rows = store.resources(project, "prompts")?;
    let names = rows
        .iter()
        .filter_map(|row| {
            let value = row["name"].as_str()?;
            (name == Some(value) || path.as_ref().is_some_and(|path| value.starts_with(path)))
                .then_some(value)
        })
        .collect::<BTreeSet<_>>();
    if rows
        .iter()
        .filter(|row| {
            row["name"]
                .as_str()
                .is_some_and(|name| !names.contains(name))
        })
        .any(|row| {
            let text = row["prompt"].to_string();
            names
                .iter()
                .any(|name| text.contains(&format!("{PROMPT_REFERENCE}{name}|")))
        })
    {
        return Err(fail(
            "CONFLICT",
            "A prompt outside this selection depends on a selected prompt",
        ));
    }
    store.transaction(|tx| {
        for name in &names {
            tx.execute(
                "DELETE FROM resources WHERE project=?1 AND kind='prompts' AND name=?2",
                params![project, name],
            )?;
        }
        Ok(())
    })?;
    Ok(json!({"deletedNames":names}))
}
