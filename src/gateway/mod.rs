mod budgets;
pub(crate) mod connections;
pub(crate) mod http;
mod routing;

use crate::shared::query::paginate;
use crate::{
    model::{iso, now_ns, parse_time},
    resources::string_list,
    shared::{fail, required},
    store::{DEFAULT_PROJECT, Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const CONFIG: &str = "local-gateway-config";

pub(crate) fn request(store: &Store, name: &str, input: &Value) -> Result<Value> {
    let config = get(store)?;
    match name {
        "aiGateway.getSetupStatus" => {
            let project = config["defaultIngestionProject"].is_object();
            let mode = config["ingestionMode"].as_str();
            Ok(
                json!({ "isConfigured": mode == Some("NONE") || project, "isRecording": mode != Some("NONE") && project }),
            )
        }
        "aiGateway.getConfig" | "aiGateway.getOverviewConfig" => {
            Ok(json!({ "config": config, "hasSpendLimits": budgets::has_limits(store)? }))
        }
        "aiGateway.getAnalyticsLabels" => {
            let keys = keys(store)?
                .into_iter()
                .map(|row| {
                    let key = &row["apiKey"];
                    json!({"id":key["id"],"name":key["note"],"detail":key["displaySecretKey"],
                    "ownerUserId":key["user"]["id"]})
                })
                .collect::<Vec<_>>();
            Ok(
                json!({"apiKeys":keys,"users":[{"id":"confuse-local","name":"Local","detail":null}]}),
            )
        }
        "aiGateway.getNotifiableMembers" | "aiGateway.getInviteeMembers" => Ok(json!([])),
        "aiGateway.executeAnalyticsQuery" => {
            let project = config["defaultIngestionProjectId"]
                .as_str()
                .filter(|_| config["ingestionMode"] != "NONE")
                .context("Choose a project to record Gateway requests")?;
            let mut query = input["query"].clone();
            if query["view"] != "observations" {
                bail!("Gateway analytics query observations");
            }
            let filters = query["filters"]
                .as_array_mut()
                .context("Gateway filters are required")?;
            filters.push(json!({"column":"aiGatewayKeyId","type":"string","operator":"is not null","value":null}));
            Ok(store.metrics(project, &query)?["data"].clone())
        }
        "aiGateway.getClientSetup" => {
            let project = config["defaultIngestionProjectId"].as_str();
            let mut rows = project
                .map(|project| store.resources(project, "llm-connections"))
                .transpose()?
                .unwrap_or_default();
            rows.extend(connections::enabled_rows(store)?);
            let formats = rows
                .iter()
                .filter_map(|row| row["format"].as_str().map(str::to_uppercase))
                .collect::<BTreeSet<_>>();
            Ok(
                json!({"gatewayBaseUrl":format!("http://127.0.0.1:{}",store.endpoint_port()?), "providers":formats,"apiProviders":formats}),
            )
        }
        "aiGateway.listApiKeys" => {
            let search = input["searchQuery"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let mut rows = keys(store)?;
            rows.retain(|row| {
                search.is_empty()
                    || row["apiKey"]["note"]
                        .as_str()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&search)
            });
            let count = rows.len();
            if input["orderBy"]["column"].is_string() {
                for row in &mut rows {
                    for key in ["createdAt", "expiresAt", "note"] {
                        row[key] = row["apiKey"][key].clone();
                    }
                }
            }
            Ok(json!({"data":paginate(rows,input)?,"totalCount":count}))
        }
        "aiGateway.getApiKeysLastUsed" => {
            let ids = string_list(&input["apiKeyIds"]);
            if ids.len() > 100 {
                bail!("Too many gateway keys");
            }
            let using = keys(store)?
                .into_iter()
                .filter_map(|row| {
                    let id = row["apiKey"]["id"].as_str()?;
                    let last = row["apiKey"]["lastUsedAt"].as_str()?;
                    ids.iter()
                        .any(|chosen| chosen == id)
                        .then(|| json!({"apiKeyId":id,"lastUsedAt":last}))
                })
                .collect::<Vec<_>>();
            Ok(json!({"isTracked":config["defaultIngestionProjectId"].is_string(),"apiKeys":using}))
        }
        "aiGateway.createApiKey" => {
            let project = if config["ingestionMode"] == "NONE" {
                config["defaultIngestionProjectId"]
                    .as_str()
                    .unwrap_or(DEFAULT_PROJECT)
            } else {
                config["defaultIngestionProjectId"]
                    .as_str()
                    .context("Select a gateway project in Settings")?
            };
            let expiry = if input["expiresAt"].is_null() {
                None
            } else {
                Some(
                    parse_time(&input["expiresAt"])
                        .filter(|time| *time > now_ns())
                        .context("Expiration date must be in the future")?,
                )
            };
            let name = key_name(input)?;
            let (metadata, allowed) = key_options(input)?;
            let spend =
                budgets::validate(&input["spendLimit"], budgets::recording_available(&config))?;
            let issued = input["issuedAs"].as_str().unwrap_or("user");
            if !matches!(issued, "user" | "serviceAccount") {
                bail!("Invalid gateway key type");
            }
            store.transaction(|tx| {
                let key = Store::write_key(tx,project,"gateway",Some(name),expiry)?;
                tx.execute("INSERT INTO gateway_key_settings(id,metadata,allowed_models,issued_as) VALUES(?1,?2,?3,?4)",
                    params![key.id,metadata,allowed,issued])?;
                tx.execute("INSERT INTO workspace_gateway_keys(id) VALUES(?1)",[&key.id])?;
                if !spend.is_null() {
                    budgets::set_key(tx, &key.id, &spend)?;
                }
                let mut result = json!(key);
                result["note"] = json!(name);
                result["expiresAt"] = json!(expiry.map(iso));
                Ok(result)
            })
        }
        "aiGateway.updateApiKey" => {
            let id = required(input, "id")?;
            let label = key_name(input)?;
            let (metadata, allowed) = key_options(input)?;
            let spend = input
                .get("spendLimit")
                .map(|value| budgets::validate(value, budgets::recording_available(&config)))
                .transpose()?;
            store.transaction(|tx| {
                let old: Option<Option<String>> = tx.query_row(
                    "SELECT allowed_models FROM keys LEFT JOIN gateway_key_settings ON keys.id=gateway_key_settings.id WHERE keys.id=?1 AND keys.kind='gateway'",
                    [id],|r|r.get(0),
                ).optional()?;
                let current = old.ok_or_else(||fail("NOT_FOUND","Gateway key not found"))?
                    .as_deref().map(decode::<Value>).transpose()?.unwrap_or(Value::Null);
                if input["previousAllowedModels"] != current {
                    return Err(fail("CONFLICT","Refresh the gateway key before changing its model restrictions"));
                }
                tx.execute("INSERT INTO key_attributes(id,note) VALUES(?1,?2)
                    ON CONFLICT(id) DO UPDATE SET note=excluded.note",params![id,label])?;
                tx.execute("INSERT INTO gateway_key_settings(id,metadata,allowed_models) VALUES(?1,?2,?3)
                    ON CONFLICT(id) DO UPDATE SET metadata=excluded.metadata,allowed_models=excluded.allowed_models",
                    params![id,metadata,allowed])?;
                if let Some(spend) = spend {
                    let managed = tx.query_row("SELECT EXISTS(SELECT 1 FROM workspace_gateway_keys WHERE id=?1)",[id],|row|row.get::<_,bool>(0))?;
                    if managed {
                        budgets::set_key(tx,id,&spend)?;
                    } else if !spend.is_null() {
                        bail!("This key uses project credentials. Create a workspace Gateway key with a budget.");
                    }
                }
                Ok(())
            })?;
            keys(store)?
                .into_iter()
                .find(|row| row["apiKey"]["id"] == id)
                .ok_or_else(|| fail("NOT_FOUND", "Gateway key not found"))
        }
        "aiGateway.revokeApiKey" => {
            let id = required(input, "id")?;
            store.transaction(|tx| {
                if tx.execute("DELETE FROM keys WHERE id=?1 AND kind='gateway'", [id])? == 0 {
                    return Err(fail("NOT_FOUND", "Gateway key not found"));
                }
                budgets::set_key(tx, id, &Value::Null)?;
                Ok(json!({"success":true}))
            })
        }
        "aiGateway.updateConfig" => {
            let project = input["defaultIngestionProjectId"].as_str();
            let mode = input["ingestionMode"]
                .as_str()
                .context("Ingestion mode is required")?;
            if !matches!(mode, "NONE" | "USAGE" | "FULL") {
                bail!("Invalid Gateway recording mode");
            }
            if mode != "NONE" && project.is_none() {
                bail!("Select a recording project");
            }
            if mode == "NONE" && budgets::has_limits(store)? {
                bail!("Remove the Gateway budgets before turning off usage recording");
            }
            let chosen = project
                .map(|id| {
                    store
                        .projects()?
                        .into_iter()
                        .find(|project| project.id == id)
                        .ok_or_else(|| fail("NOT_FOUND", "Project not found"))
                })
                .transpose()?;
            let value = json!({ "organizationId":"local", "defaultIngestionProjectId": project,
                "defaultIngestionProject": chosen, "ingestionMode": mode });
            store.access(|conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
                    (CONFIG, value.to_string()),
                )?;
                Ok(())
            })?;
            Ok(value)
        }
        _ if budgets::handles(name) => budgets::request(store, &config, name, input),
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn key_name(input: &Value) -> Result<&str> {
    let name = required(input, "name")?.trim();
    if name.is_empty() || name.chars().count() > 500 {
        bail!("Gateway keys need a name");
    }
    Ok(name)
}

fn key_options(input: &Value) -> Result<(String, Option<String>)> {
    let metadata = if input["metadata"].is_null() {
        "{}".to_owned()
    } else {
        if input["metadata"].as_object().is_none() {
            bail!("Invalid gateway key metadata");
        }
        input["metadata"].to_string()
    };
    let values = input["allowedModels"].as_array();
    if (!input["allowedModels"].is_null() && values.is_none())
        || values.is_some_and(|values| {
            values.len() > 100
                || values.iter().any(|value| {
                    value.as_str().is_none_or(|pattern| {
                        pattern.trim().trim_start_matches('-').is_empty()
                            || pattern.chars().count() > 500
                    })
                })
        })
    {
        bail!("Invalid gateway model patterns");
    }
    let mut seen = BTreeSet::new();
    let patterns = values
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|pattern| seen.insert(*pattern))
        .collect::<Vec<_>>();
    Ok((
        metadata,
        (!patterns.is_empty()).then(|| json!(patterns).to_string()),
    ))
}

fn keys(store: &Store) -> Result<Vec<Value>> {
    let mut rows = store.access(|conn| {
        let mut query = conn.prepare("SELECT keys.id, public, display, created_ns, note, expires_ns,
            metadata, allowed_models, issued_as, last_used_ns FROM keys LEFT JOIN key_attributes ON keys.id=key_attributes.id
            LEFT JOIN gateway_key_settings ON keys.id=gateway_key_settings.id WHERE kind='gateway' ORDER BY created_ns DESC")?;
        let mut rows = query.query([])?;
        let mut output = Vec::new();
        while let Some(r) = rows.next()? {
            let metadata = r.get::<_,Option<String>>(6)?.map(|value|decode::<Value>(&value)).transpose()?.unwrap_or_else(||json!({}));
            let allowed = r.get::<_,Option<String>>(7)?.map(|value|decode::<Value>(&value)).transpose()?;
            let owner = if r.get::<_,Option<String>>(8)?.as_deref()==Some("serviceAccount") {
                Value::Null
            } else {json!({"id":"confuse-local","name":"Local","email":null,"image":null})};
            output.push(json!({"metadata":metadata,"allowedModels":allowed,"spendLimit":null,"hasSeveralSpendLimits":false,
                "apiKey":{"id":r.get::<_,String>(0)?,"publicKey":r.get::<_,String>(1)?,"displaySecretKey":r.get::<_,String>(2)?,
                "createdAt":iso(r.get(3)?),"note":r.get::<_,Option<String>>(4)?,"expiresAt":r.get::<_,Option<i64>>(5)?.map(iso),
                "lastUsedAt":r.get::<_,Option<i64>>(9)?.map(iso),"user":owner,"createdByUserId":"confuse-local"}
            }));
        }
        Ok(output)
    })?;
    if budgets::has_limits(store)? {
        for row in &mut rows {
            row["spendLimit"] = budgets::own_key_limit(store, required(&row["apiKey"], "id")?)?;
        }
    }
    Ok(rows)
}

pub(crate) fn get(store: &Store) -> Result<Value> {
    let existing: Option<String> = store.access(|conn| {
        Ok(conn
            .query_row("SELECT value FROM settings WHERE key=?1", [CONFIG], |row| {
                row.get(0)
            })
            .optional()?)
    })?;
    if let Some(data) = existing {
        return Ok(serde_json::from_str(&data)?);
    }
    Ok(Value::Null)
}

pub(crate) fn clear_ingestion_project(tx: &rusqlite::Transaction<'_>, project: &str) -> Result<()> {
    tx.execute("DELETE FROM settings WHERE key=?1 AND json_extract(value,'$.defaultIngestionProjectId')=?2",
        params![CONFIG,project])?;
    Ok(())
}

#[derive(Eq, PartialEq)]
pub(crate) enum Recording {
    None,
    Usage,
    Full,
}

pub(crate) fn recording(store: &Store, workspace_key: bool) -> Result<Recording> {
    if !workspace_key {
        return Ok(Recording::Full);
    }
    Ok(match get(store)?["ingestionMode"].as_str() {
        Some("NONE") => Recording::None,
        Some("USAGE") => Recording::Usage,
        Some("FULL") => Recording::Full,
        _ => return Err(fail("CONFLICT", "Select a gateway project in Settings")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn created_gateway_key_enforces_patterns_at_the_public_gateway() {
        let store = Store::memory().unwrap();
        let project = crate::store::DEFAULT_PROJECT;
        request(
            &store,
            "aiGateway.updateConfig",
            &json!({
                "defaultIngestionProjectId":project,"ingestionMode":"FULL",
            }),
        )
        .unwrap();
        store
            .configure_provider(
                project,
                json!({
                    "name":"fixture","format":"openai","baseUrl":"http://127.0.0.1:9/v1",
                    "model":"approved-base","customModels":["approved-denied","unrelated"],
                }),
            )
            .unwrap();
        let created = request(
            &store,
            "aiGateway.createApiKey",
            &json!({
                "name":"restricted","metadata":{"fixture":"yes"},
                "allowedModels":["FIXTURE:approved-*","-*denied"],
            }),
        )
        .unwrap();
        let secret = created["secretKey"].as_str().unwrap();
        let id = created["id"].as_str().unwrap();
        assert_eq!(
            store.project_for_gateway_key(secret).unwrap().as_deref(),
            Some(project)
        );
        let router = crate::api::router(store.clone());
        let model_list = router
            .clone()
            .oneshot(
                Request::get("/openai/v1/models")
                    .header("Authorization", format!("Bearer {secret}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(model_list.into_body(), 1_048_576)
            .await
            .unwrap();
        let models: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(models["data"].as_array().unwrap().len(), 1);
        assert_eq!(models["data"][0]["id"], "fixture:approved-base");
        let forbidden = router
            .oneshot(
                Request::post("/openai/v1/chat/completions")
                    .header("Authorization", format!("Bearer {secret}"))
                    .body(Body::from(
                        json!({"model":"fixture:approved-denied"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        let listed = request(&store, "aiGateway.listApiKeys", &json!({})).unwrap();
        assert!(listed["data"][0]["apiKey"].get("secretKey").is_none());
        request(&store, "aiGateway.revokeApiKey", &json!({"id":id})).unwrap();
        assert!(store.project_for_gateway_key(secret).unwrap().is_none());
    }

    #[tokio::test]
    async fn workspace_gateway_prices_usage_without_payloads_and_enforces_the_budget() {
        use crate::providers::GATEWAY_CONNECTIONS;
        use axum::{Json, Router, routing::post};
        let store = Store::memory().unwrap();
        let selected = store.create_project("Workspace gateway").unwrap();
        request(
            &store,
            "aiGateway.updateConfig",
            &json!({
                "defaultIngestionProjectId":selected.id,"ingestionMode":"USAGE",
            }),
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let mock =
            tokio::spawn(async move {
                let app = Router::new().route(
                "/v1/chat/completions",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["model"], "gpt-4o");
                    Json(json!({"choices":[{"message":{"content":"Answer","tool_calls":[{
                        "id":"call", "type":"function",
                        "function":{"name":"lookup","arguments":"{}"}
                    }]}}],
                        "usage":{"prompt_tokens":12,"completion_tokens":10,"total_tokens":22},
                    }))
                }),
            );
                axum::serve(listener, app).await.unwrap();
            });
        store
            .configure_provider_for(
                DEFAULT_PROJECT,
                GATEWAY_CONNECTIONS,
                json!({
                    "name":"catalog","provider":"OPENAI","status":"ENABLED","format":"openai",
                    "baseUrl":endpoint,"model":"gpt-4o","discoveredModels":["gpt-4o"],
                }),
            )
            .unwrap();
        let key = request(&store,"aiGateway.createApiKey",&json!({
            "name":"usage only","spendLimit":{"interval":"TOTAL","limitUsd":0.0001,"alertThresholds":[100]},
        })).unwrap();
        let secret = key["secretKey"].as_str().unwrap();
        let call = || {
            Request::post("/openai/v1/chat/completions")
            .header("Authorization",format!("Bearer {secret}"))
            .header("Content-Type","application/json")
            .body(Body::from(json!({"model":"catalog:gpt-4o","messages":[{"role":"user","content":"Sample"}],
                "tools":[{"type":"function","function":{"name":"lookup"}}]}).to_string()))
            .unwrap()
        };
        let gateway = crate::api::router(store.clone());
        let response = gateway.clone().oneshot(call()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let _ = axum::body::to_bytes(response.into_body(), 1_048_576)
            .await
            .unwrap();
        let (rows, count) = store
            .observations(&selected.id, None, None, 100, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert!(rows[0].input.is_null() && rows[0].output.is_null());
        assert!(rows[0].metadata.get("tools").is_none());
        assert!(rows[0].metadata.get("toolCalls").is_none());
        assert_eq!(rows[0].usage["total"], 22);
        assert!(rows[0].cost["total"].as_f64().unwrap() > 0.0001);
        assert_eq!(
            store
                .observations(DEFAULT_PROJECT, None, None, 100, 0)
                .unwrap()
                .1,
            0
        );
        let spend = request(
            &store,
            "aiGateway.getApiKeysSpend",
            &json!({"apiKeyIds":[key["id"]]}),
        )
        .unwrap();
        assert_eq!(spend["apiKeys"][0]["spentUsd"], rows[0].cost["total"]);
        assert_eq!(
            gateway.clone().oneshot(call()).await.unwrap().status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        let notifications = store.notifications(&selected.id).unwrap();
        assert_eq!(notifications.len(), 1);
        request(
            &store,
            "aiGateway.resetSpendLimit",
            &json!({"scope":"API_KEY","subjectId":key["id"]}),
        )
        .unwrap();
        assert_eq!(
            gateway.oneshot(call()).await.unwrap().status(),
            StatusCode::OK
        );
        mock.abort();
    }
}
