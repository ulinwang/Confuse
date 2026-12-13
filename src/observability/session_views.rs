use crate::shared::fail;
use crate::{resources::string_list, shared::required, store::Store};
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const KIND: &str = "session-views";
const MESSAGES: &str = "messages";

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    match name {
        "sessionViews.list" => Ok(json!(list(store, project)?)),
        "sessionViews.create" | "sessionViews.update" => {
            let previous = if name == "sessionViews.update" {
                Some(find(store, project, required(input, "id")?)?)
            } else {
                None
            };
            let label = required(input, "name")?.trim();
            let ownership = input["ownership"]
                .as_str()
                .or_else(|| previous.as_ref()?.get("ownership")?.as_str())
                .unwrap_or("PRIVATE");
            if label.is_empty()
                || label.chars().count() > 200
                || !matches!(ownership, "PRIVATE" | "PROJECT")
                || !matches!(input["viewMode"].as_str(), Some("list" | "conversational"))
                || !matches!(input["unmatchedTraces"].as_str(), Some("show" | "hide"))
                || input["filters"].as_array().is_none()
            {
                bail!("Invalid session view");
            }
            let views = list(store, project)?;
            let prefs = preferences(store, project)?;
            let id = previous.as_ref().and_then(|row| row["id"].as_str());
            if ownership == "PRIVATE"
                && previous
                    .as_ref()
                    .is_some_and(|row| row["ownership"] == "PROJECT")
            {
                store.access(|conn| check_view_usage(conn, project, id.unwrap_or_default()))?;
            }
            store.transaction(|tx| {
                let row = Store::write_resource(tx,project,KIND,json!({
                    "id":id,"name":label,"ownership":ownership,"createdBy":"confuse-local",
                    "viewMode":input["viewMode"],"unmatchedTraces":input["unmatchedTraces"],"filters":input["filters"],
                    "isPinnedByDefaultForProject":ownership=="PROJECT" && previous.as_ref().is_some_and(|row|row["isPinnedByDefaultForProject"]==true),
                }))?;
                if id.is_none() {
                    let mut pins = resolve_pins(&views,&prefs);
                    pins.push(required(&row,"id")?.to_owned());
                    write_preferences(tx,project,&pins,&string_list(&prefs["unpinned"]))?;
                }
                Ok(json!({"view":wire(row)}))
            })
        }
        "sessionViews.delete" => {
            let id = required(input, "id")?;
            store.transaction(|tx| {
                check_view_usage(tx, project, id)?;
                if tx.execute(
                    "DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
                    params![project, KIND, id],
                )? == 0
                {
                    return Err(fail("NOT_FOUND", "Session view not found"));
                }
                Ok(Value::Null)
            })
        }
        "sessionViews.preferences" => Ok(
            json!({"pinnedViewIds":resolve_pins(&list(store,project)?,&preferences(store,project)?)}),
        ),
        "sessionViews.setPreferences" => {
            let pins = string_list(&input["pinnedViewIds"]);
            let unpinned = string_list(&input["unpinnedViewIds"]);
            if pins.len() > 1000 || unpinned.len() > 1000 {
                bail!("Too many session views");
            }
            let visited = list(store, project)?;
            let pins = valid_ids(&visited, pins);
            let unpinned = valid_ids(&visited, unpinned)
                .into_iter()
                .filter(|id| !pins.contains(id))
                .collect::<Vec<_>>();
            store.access(|conn| write_preferences(conn, project, &pins, &unpinned))?;
            Ok(Value::Null)
        }
        "sessionViews.setDefaultPin" => {
            let id = required(input, "id")?;
            let current = find(store, project, id)?;
            let pinned = input["isPinnedByDefaultForProject"]
                .as_bool()
                .ok_or_else(|| fail("BAD_REQUEST", "Pin state is required"))?;
            if current["ownership"] == "PRIVATE" && (input["promoteToProject"] != true || !pinned) {
                bail!("Convert this private view to a project view before pinning it by default");
            }
            store.put_resource(
                project,
                KIND,
                json!({"id":id,"ownership":"PROJECT","isPinnedByDefaultForProject":pinned}),
            )?;
            Ok(Value::Null)
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

pub(crate) fn queue_config(store: &Store, project: &str, id: &str) -> Result<Value> {
    let view = find(store, project, id)?;
    if view["ownership"] != "PROJECT" {
        bail!("Choose a project session view");
    }
    Ok(json!({
        "filters": view["filters"], "viewMode":view["viewMode"], "unmatchedTraces":view["unmatchedTraces"],
    }))
}

fn check_view_usage(conn: &rusqlite::Connection, project: &str, id: &str) -> Result<()> {
    let used = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind='annotation-queues'
          AND json_extract(data,'$.sessionViewId')=?2)",
        params![project, id],
        |row| row.get::<_, bool>(0),
    )?;
    if used {
        return Err(fail(
            "CONFLICT",
            "Choose another session view for the annotation queues that use it",
        ));
    }
    Ok(())
}

fn find(store: &Store, project: &str, id: &str) -> Result<Value> {
    store
        .resource(project, KIND, id)?
        .filter(|row| row["id"] == id)
        .map(wire)
        .ok_or_else(|| fail("NOT_FOUND", "Session view not found"))
}

fn list(store: &Store, project: &str) -> Result<Vec<Value>> {
    let mut rows = store.resources(project, KIND)?;
    rows.reverse();
    Ok(rows.into_iter().map(wire).collect())
}

fn wire(mut row: Value) -> Value {
    row["canEdit"] = json!(true);
    row["createdByUser"] = json!({"name":"Local","image":null,"email":null});
    row
}

fn valid_ids(views: &[Value], ids: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    ids.into_iter()
        .filter(|id| {
            (id == MESSAGES || views.iter().any(|view| view["id"] == id.as_str()))
                && seen.insert(id.clone())
        })
        .collect()
}

fn resolve_pins(views: &[Value], prefs: &Value) -> Vec<String> {
    let mut pins = valid_ids(views, string_list(&prefs["pins"]));
    let unpinned = string_list(&prefs["unpinned"]);
    if !pins.iter().chain(&unpinned).any(|id| id == MESSAGES) {
        pins.insert(0, MESSAGES.to_owned());
    }
    for view in views
        .iter()
        .filter(|view| view["isPinnedByDefaultForProject"] == true)
    {
        if let Some(id) = view["id"].as_str()
            && !pins.iter().chain(&unpinned).any(|item| item == id)
        {
            pins.push(id.to_owned());
        }
    }
    pins
}

fn preferences(store: &Store, project: &str) -> Result<Value> {
    store.access(|conn| {
        let row: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key=?1",
                [format!("session-view-pins:{project}")],
                |r| r.get(0),
            )
            .optional()?;
        row.map(|value| Ok(serde_json::from_str(&value)?))
            .unwrap_or(Ok(Value::Null))
    })
}

fn write_preferences(
    conn: &rusqlite::Connection,
    project: &str,
    pins: &[String],
    unpinned: &[String],
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
        (
            format!("session-view-pins:{project}"),
            json!({"pins":pins,"unpinned":unpinned}).to_string(),
        ),
    )?;
    Ok(())
}
