use super::{fail, tracing::paginate};
use crate::{
    desktop::required,
    model::{iso, now_ns, parse_time},
    resources::string_list,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const CONFIG: &str = "local-gateway-config";

pub(super) fn request(store: &Store, name: &str, input: &Value) -> Result<Value> {
    let config = get(store)?;
    match name {
        "aiGateway.getSetupStatus" => {
            let project = config["defaultIngestionProject"].is_object();
            let mode = config["ingestionMode"].as_str();
            Ok(
                json!({ "isConfigured": mode == Some("NONE") || project, "isRecording": mode != Some("NONE") && project }),
            )
        }
        "aiGateway.getConfig" => Ok(config),
        "aiGateway.getClientSetup" => {
            let project = config["defaultIngestionProjectId"].as_str();
            let rows = project
                .map(|project| store.resources(project, "llm-connections"))
                .transpose()?
                .unwrap_or_default();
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
            let project = config["defaultIngestionProjectId"]
                .as_str()
                .context("Select a gateway project in Settings")?;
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
            let issued = input["issuedAs"].as_str().unwrap_or("user");
            if !matches!(issued, "user" | "serviceAccount") {
                bail!("Invalid gateway key type");
            }
            store.transaction(|tx| {
                let key = Store::write_key(tx,project,"gateway",Some(name),expiry)?;
                tx.execute("INSERT INTO gateway_key_settings(id,metadata,allowed_models,issued_as) VALUES(?1,?2,?3,?4)",
                    params![key.id,metadata,allowed,issued])?;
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
                Ok(())
            })?;
            keys(store)?
                .into_iter()
                .find(|row| row["apiKey"]["id"] == id)
                .ok_or_else(|| fail("NOT_FOUND", "Gateway key not found"))
        }
        "aiGateway.revokeApiKey" => {
            let id = required(input, "id")?;
            store.access(|conn| {
                if conn.execute("DELETE FROM keys WHERE id=?1 AND kind='gateway'", [id])? == 0 {
                    return Err(fail("NOT_FOUND", "Gateway key not found"));
                }
                Ok(json!({"success":true}))
            })
        }
        "aiGateway.getOverviewConfig" => Ok(json!({ "config": config, "hasSpendLimits": false })),
        "aiGateway.updateConfig" => {
            let project = input["defaultIngestionProjectId"].as_str();
            let mode = input["ingestionMode"]
                .as_str()
                .context("Ingestion mode is required")?;
            // Existing project-issued gateway keys always record into their
            // own project. Other modes require a change to that contract.
            if mode != "FULL" {
                bail!("Choose full recording into a local project");
            }
            let id = project.context("Select a recording project")?;
            let chosen = store
                .projects()?
                .into_iter()
                .find(|project| project.id == id)
                .ok_or_else(|| fail("NOT_FOUND", "Project not found"))?;
            let value = json!({ "organizationId":"local", "defaultIngestionProjectId": chosen.id,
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
    if !input["spendLimit"].is_null() {
        bail!("Spend limits are unavailable for local gateway keys");
    }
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
    store.access(|conn| {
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
            } else {json!({"name":"Local","email":null,"image":null})};
            output.push(json!({"metadata":metadata,"allowedModels":allowed,"spendLimit":null,"hasSeveralSpendLimits":false,
                "apiKey":{"id":r.get::<_,String>(0)?,"publicKey":r.get::<_,String>(1)?,"displaySecretKey":r.get::<_,String>(2)?,
                "createdAt":iso(r.get(3)?),"note":r.get::<_,Option<String>>(4)?,"expiresAt":r.get::<_,Option<i64>>(5)?.map(iso),
                "lastUsedAt":r.get::<_,Option<i64>>(9)?.map(iso),"user":owner,"createdByUserId":"confuse-local"}
            }));
        }
        Ok(output)
    })
}

fn get(store: &Store) -> Result<Value> {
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
}
