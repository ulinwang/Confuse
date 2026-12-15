use crate::{
    model::{iso, now_ns, parse_time},
    providers::{GATEWAY_CONNECTIONS, Provider},
    resources::string_list,
    shared::{fail, required},
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

const CATALOG_TTL_NS: i64 = 300_000_000_000;

pub(crate) fn handles(procedure: &str) -> bool {
    matches!(
        procedure,
        "aiGateway.listConnections"
            | "aiGateway.getConnection"
            | "aiGateway.testConnection"
            | "aiGateway.createConnection"
            | "aiGateway.updateConnection"
            | "aiGateway.deleteConnection"
            | "aiGateway.updateConnectionModels"
            | "aiGateway.addConnectionCustomModel"
            | "aiGateway.removeConnectionCustomModel"
            | "aiGateway.testConnectionModel"
            | "aiGateway.listModelConnections"
            | "aiGateway.refreshModels"
            | "aiGateway.getConnectionModels"
            | "aiGateway.syncModels"
            | "aiGateway.retryConnection"
    )
}

pub(crate) async fn request(store: &Store, procedure: &str, input: &Value) -> Result<Value> {
    match procedure {
        "aiGateway.listConnections" => list(store, input),
        "aiGateway.getConnection" => Ok(wire(&get(store,input)?)),
        "aiGateway.listModelConnections" => Ok(json!(enabled_rows(store)?.iter().map(|row| json!({
            "id":row["id"], "name":row["name"], "provider":row["provider"], "allowedModels":row["allowedModels"],
        })).collect::<Vec<_>>())),
        "aiGateway.testConnection" | "aiGateway.createConnection" | "aiGateway.updateConnection" => {
            change(store,procedure,input).await
        }
        "aiGateway.deleteConnection" => {
            let row = get(store,input)?;
            if !store.remove_provider_for(DEFAULT_PROJECT,GATEWAY_CONNECTIONS,required(&row,"id")?)? {
                return Err(fail("NOT_FOUND","Gateway connection not found"));
            }
            Ok(json!({"success":true}))
        }
        "aiGateway.updateConnectionModels" | "aiGateway.addConnectionCustomModel" | "aiGateway.removeConnectionCustomModel" => {
            model_access(store,procedure,input)
        }
        "aiGateway.testConnectionModel" => test_model(store,input).await,
        "aiGateway.getConnectionModels" | "aiGateway.retryConnection" => {
            let row = get(store,input)?;
            refresh(store,row,procedure == "aiGateway.retryConnection").await
        }
        "aiGateway.refreshModels" | "aiGateway.syncModels" => {
            let force = procedure == "aiGateway.syncModels";
            let rows = store.resources(DEFAULT_PROJECT,GATEWAY_CONNECTIONS)?;
            let catalogs = futures_util::stream::iter(rows).map(|row| refresh(store,row,force))
                .buffered(4).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>>>()?;
            Ok(json!(catalogs))
        }
        _ => Err(fail("NOT_IMPLEMENTED", format!("Workspace procedure is unavailable: {procedure}"))),
    }
}

pub(crate) fn enabled_rows(store: &Store) -> Result<Vec<Value>> {
    Ok(store
        .resources(DEFAULT_PROJECT, GATEWAY_CONNECTIONS)?
        .into_iter()
        .filter(|row| row["status"] == "ENABLED")
        .collect())
}

fn list(store: &Store, input: &Value) -> Result<Value> {
    let mut rows = store.resources(DEFAULT_PROJECT, GATEWAY_CONNECTIONS)?;
    rows.sort_by(|a, b| {
        a["createdAt"]
            .as_str()
            .cmp(&b["createdAt"].as_str())
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    let limit = input["limit"].as_u64().unwrap_or(50);
    if !(1..=100).contains(&limit) {
        bail!("Invalid pagination limit");
    }
    let start = input["cursor"]
        .as_str()
        .map(|id| {
            rows.iter()
                .position(|row| row["id"] == id)
                .map(|index| index + 1)
                .context("Invalid connection cursor")
        })
        .transpose()?
        .unwrap_or_default();
    let mut data = rows
        .iter()
        .skip(start)
        .take(limit as usize + 1)
        .map(wire)
        .collect::<Vec<_>>();
    let has_more = data.len() > limit as usize;
    data.truncate(limit as usize);
    let next = data
        .last()
        .filter(|_| has_more)
        .map(|row| row["id"].clone());
    Ok(json!({"data":data,"nextCursor":next}))
}

fn get(store: &Store, input: &Value) -> Result<Value> {
    let id = required(input, "id")?;
    store
        .resource(DEFAULT_PROJECT, GATEWAY_CONNECTIONS, id)?
        .filter(|row| row["id"] == id)
        .ok_or_else(|| fail("NOT_FOUND", "Gateway connection not found"))
}

fn wire(row: &Value) -> Value {
    json!({"id":row["id"],"organizationId":"local","name":row["name"],"provider":row["provider"],
        "status":row["status"],"displaySecret":row["displaySecret"],"createdById":"confuse-local",
        "allowedModels":row["allowedModels"],"customModels":string_list(&row["customModels"]).into_iter().map(|id|json!({"id":id})).collect::<Vec<_>>(),
        "baseURL":row["customBaseUrl"],"config":row["config"],"extraHeaderKeys":[],
        "createdAt":row["createdAt"],"updatedAt":row["updatedAt"]})
}

fn supported(provider: &str) -> Result<(&'static str, &'static str, &'static str)> {
    match provider {
        "OPENAI" => Ok(("openai", "https://api.openai.com/v1", "gpt-4.1-mini")),
        "ANTHROPIC" => Ok((
            "anthropic",
            "https://api.anthropic.com/v1",
            "claude-sonnet-4-6",
        )),
        "OPENROUTER" => Ok((
            "openai",
            "https://openrouter.ai/api/v1",
            "openai/gpt-4.1-mini",
        )),
        "XAI" => Ok(("openai", "https://api.x.ai/v1", "grok-3-mini")),
        "VERCEL" => Ok((
            "openai",
            "https://ai-gateway.vercel.sh/v1",
            "openai/gpt-4.1-mini",
        )),
        "GOOGLE_AI_STUDIO" => Ok((
            "openai",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "gemini-2.5-flash",
        )),
        _ => bail!("Choose an API-key provider supported by the local gateway"),
    }
}

async fn change(store: &Store, procedure: &str, input: &Value) -> Result<Value> {
    let testing = procedure == "aiGateway.testConnection";
    let creating = procedure == "aiGateway.createConnection";
    let original = if input["id"].is_string() {
        get(store, input)?
    } else {
        Value::Null
    };
    if !testing && !creating && original.is_null() {
        bail!("A connection ID is required");
    }
    let catalog_provider = input["provider"]
        .as_str()
        .or_else(|| original["provider"].as_str())
        .context("A provider is required")?;
    if original["provider"]
        .as_str()
        .is_some_and(|before| before != catalog_provider)
    {
        bail!("Create a new connection to switch providers");
    }
    let (format, default_endpoint, default_model) = supported(catalog_provider)?;
    let base = input.get("baseURL").unwrap_or(&original["customBaseUrl"]);
    if !base.is_null() && base.as_str().is_none() {
        bail!("Invalid gateway endpoint URL");
    }
    if input["extraHeaders"]
        .as_object()
        .is_some_and(|headers| !headers.is_empty())
    {
        bail!("Additional headers are unavailable for this provider connection");
    }
    let base_url = base.as_str().unwrap_or(default_endpoint);
    let secret = input["credential"]
        .as_str()
        .map(str::trim)
        .filter(|secret| !secret.is_empty());
    if (testing || creating) && secret.is_none() {
        bail!("A gateway credential is required");
    }
    if secret.is_some_and(|secret| secret.len() > 8192) {
        bail!("Invalid gateway credential");
    }
    let label = input["name"]
        .as_str()
        .or_else(|| original["name"].as_str())
        .unwrap_or("connection")
        .trim();
    if !testing
        && (label.is_empty()
            || label.len() > 100
            || label
                .bytes()
                .any(|byte| !byte.is_ascii_alphanumeric() && !b"_-.".contains(&byte)))
    {
        bail!("Use letters, numbers, periods, hyphens or underscores in the connection name");
    }
    let id = original["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let mut row = json!({"id":id,"name":label,"provider":catalog_provider,"format":format,
        "baseUrl":base_url,"customBaseUrl":base,"model":original["model"].as_str().unwrap_or(default_model),
        "config":input.get("config").unwrap_or(&original["config"]),"apiKey":secret,
        "displaySecret":if secret.is_some() {json!("••••••••")} else {original["displaySecret"].clone()},
    });
    let provider = Provider::from_value(&row)?;
    let endpoint_changed = !original.is_null()
        && Provider::from_value(&original)?.endpoint("")? != provider.endpoint("")?;
    if endpoint_changed && secret.is_none() {
        bail!("Re-enter the credential before changing the model endpoint");
    }
    let duplicate = store
        .resources(DEFAULT_PROJECT, GATEWAY_CONNECTIONS)?
        .iter()
        .any(|row| {
            row["id"] != id
                && row["name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(label))
        });
    if !testing && duplicate {
        return Err(fail(
            "CONFLICT",
            "A gateway connection with this name already exists",
        ));
    }
    if let Some(secret) = secret {
        let result = provider.list_models(DEFAULT_PROJECT, Some(secret)).await;
        let (status, models) = match result {
            Ok(value) => value,
            Err(_) if testing => {
                return Ok(json!({"success":false,"providerResponse":{
                    "status":null,"statusText":null,"body":"Could not read the provider model catalog"
                }}));
            }
            Err(_) => bail!("Could not read the provider model catalog"),
        };
        let denied = !base.is_null() && matches!(status, 403..=405);
        if !(200..300).contains(&status) && !denied {
            if testing {
                return Ok(json!({"success":false,"providerResponse":{
                    "status":status,"statusText":null,"body":"The provider rejected the model catalog request"
                }}));
            }
            bail!("The provider rejected the model catalog request (HTTP {status})");
        }
        if testing {
            return Ok(json!({"success":true,"modelListingDenied":denied}));
        }
        row["discoveredModels"] = json!(models);
        row["catalogCheckedAt"] = json!(iso(now_ns()));
        row["modelListingDenied"] = json!(denied);
    }
    let status = input["status"].as_str().unwrap_or_else(|| {
        if creating || secret.is_some() {
            "ENABLED"
        } else {
            original["status"].as_str().unwrap_or("ENABLED")
        }
    });
    if !matches!(status, "ENABLED" | "DISABLED" | "ERROR") {
        bail!("Invalid connection status");
    }
    row["status"] = json!(status);
    let saved = store.configure_provider_for(DEFAULT_PROJECT, GATEWAY_CONNECTIONS, row)?;
    Ok(wire(&saved))
}

pub(crate) fn models(row: &Value) -> BTreeSet<String> {
    string_list(&row["discoveredModels"])
        .into_iter()
        .chain(string_list(&row["customModels"]))
        .collect()
}

pub(crate) fn model_enabled(row: &Value, model: &str) -> bool {
    row["allowedModels"]
        .as_array()
        .is_none_or(|list| list.iter().any(|candidate| candidate == model))
}

fn clean_model(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 500 || name.chars().any(char::is_control) {
        bail!("Invalid model ID");
    }
    Ok(name)
}

fn model_access(store: &Store, procedure: &str, input: &Value) -> Result<Value> {
    let row = get(store, input)?;
    let id = required(&row, "id")?;
    let expected = parse_time(&input["expectedUpdatedAt"])
        .context("Refresh the connection before changing models")?;
    if parse_time(&row["updatedAt"]) != Some(expected) {
        return Err(fail(
            "CONFLICT",
            "Model access changed while this page was open. Reload and try again.",
        ));
    }
    let update = match procedure {
        "aiGateway.updateConnectionModels" => {
            let value = &input["allowedModels"];
            let allowed = if value.is_null() {
                Value::Null
            } else {
                let models = value
                    .as_array()
                    .filter(|values| values.len() <= 3000)
                    .context("Invalid allowed model list")?;
                let cleaned = models
                    .iter()
                    .map(|name| clean_model(name.as_str().context("Invalid model ID")?))
                    .collect::<Result<BTreeSet<_>>>()?;
                json!(cleaned)
            };
            json!({"id":id,"allowedModels":allowed})
        }
        _ => {
            let name = clean_model(required(input, "model")?)?;
            let mut custom = string_list(&row["customModels"])
                .into_iter()
                .collect::<BTreeSet<_>>();
            if procedure == "aiGateway.addConnectionCustomModel" {
                if custom.len() >= 300 {
                    bail!("Too many custom models");
                }
                custom.insert(name.to_owned());
            } else {
                custom.remove(name);
            }
            json!({"id":id,"customModels":custom})
        }
    };
    Ok(wire(&store.put_resource(
        DEFAULT_PROJECT,
        GATEWAY_CONNECTIONS,
        update,
    )?))
}

fn wire_catalog(row: &Value) -> Value {
    let ids = models(row);
    let mut api_formats = BTreeMap::new();
    for model in &ids {
        let formats = if row["format"] == "anthropic" {
            vec!["anthropic.messages"]
        } else if Provider::is_embedding_model(model) {
            vec!["openai.embeddings"]
        } else {
            vec!["openai.chat-completions"]
        };
        api_formats.insert(model, formats);
    }
    json!({"connectionId":row["id"],"success":true,"models":ids,"modelApiFormats":api_formats,
        "modelListingDenied":row["modelListingDenied"] == true})
}

async fn refresh(store: &Store, row: Value, force: bool) -> Result<Value> {
    let checked = parse_time(&row["catalogCheckedAt"]).unwrap_or(0);
    if !force && (checked > now_ns() - CATALOG_TTL_NS || row["status"] == "DISABLED") {
        return Ok(wire_catalog(&row));
    }
    let provider = Provider::from_value(&row)?;
    let result = provider.list_models(DEFAULT_PROJECT, None).await;
    let id = required(&row, "id")?;
    let mut update = json!({"id":id,"catalogCheckedAt":iso(now_ns())});
    let (status, models) = match result {
        Ok(value) => value,
        Err(_) => return Ok(json!({"connectionId":id,"success":false,"error":"timeout"})),
    };
    let denied = !row["customBaseUrl"].is_null() && matches!(status, 403..=405);
    if !(200..300).contains(&status) && !denied {
        let error = match status {
            401 | 403 => "unauthorized",
            429 => "rate_limited",
            _ => "provider_error",
        };
        if error == "unauthorized" && row["customBaseUrl"].is_null() && row["status"] == "ENABLED" {
            update["status"] = json!("ERROR");
            store.put_resource(DEFAULT_PROJECT, GATEWAY_CONNECTIONS, update)?;
        }
        return Ok(json!({"connectionId":id,"success":false,"error":error}));
    }
    if force && row["status"] == "ERROR" {
        update["status"] = json!("ENABLED");
    }
    update["discoveredModels"] = json!(models);
    update["modelListingDenied"] = json!(denied);
    Ok(wire_catalog(&store.put_resource(
        DEFAULT_PROJECT,
        GATEWAY_CONNECTIONS,
        update,
    )?))
}

async fn test_model(store: &Store, input: &Value) -> Result<Value> {
    let row = get(store, input)?;
    let provider = Provider::from_value(&row)?;
    let model = clean_model(required(input, "model")?)?;
    let start = Instant::now();
    let call = async {
        if provider.format == "openai" && Provider::is_embedding_model(model) {
            provider
                .test_embedding(DEFAULT_PROJECT, model, None)
                .await?;
        } else {
            provider
                .complete(DEFAULT_PROJECT, Some(model), "Reply with OK.")
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    Ok(
        match tokio::time::timeout(Duration::from_secs(15), call).await {
            Ok(Ok(())) => json!({"success":true,"durationMs":start.elapsed().as_millis() as u64}),
            Ok(Err(error)) => json!({"success":false,"error":error.to_string()}),
            Err(_) => json!({"success":false,"error":"The model test timed out"}),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};

    const MODEL: &str = "Qwen/Qwen3-VL-Embedding-8B";

    #[test]
    fn catalog_recognizes_embedding_models_regardless_of_case() {
        let mut row = json!({"format":"openai","discoveredModels":[MODEL,"chat"],
            "customModels":["text-embedding-3-small","CUSTOM-EMBEDDING"]});
        let catalog = wire_catalog(&row);
        let formats = &catalog["modelApiFormats"];
        for id in [MODEL, "text-embedding-3-small", "CUSTOM-EMBEDDING"] {
            assert_eq!(formats[id], json!(["openai.embeddings"]));
        }
        assert_eq!(formats["chat"], json!(["openai.chat-completions"]));
        row["format"] = json!("anthropic");
        assert_eq!(
            wire_catalog(&row)["modelApiFormats"][MODEL],
            json!(["anthropic.messages"])
        );
    }

    #[tokio::test]
    async fn model_test_requires_an_embedding_from_the_embeddings_endpoint() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let store = Store::memory()?;
        let row = store.configure_provider_for(
            DEFAULT_PROJECT,
            GATEWAY_CONNECTIONS,
            json!({
                "name":"fixture","format":"openai","model":"chat",
                "baseUrl":format!("http://{}/v1",listener.local_addr()?),
            }),
        )?;
        let app = Router::new().route(
            "/v1/embeddings",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["input"], "test");
                assert!(body.get("dimensions").is_none());
                let vector = match body["model"].as_str().unwrap() {
                    MODEL => json!([0, -0.5, 0.25]),
                    "empty-embedding" => json!([]),
                    "zero-embedding" => json!([0, 0]),
                    "invalid-embedding" => json!([1, "bad"]),
                    _ => return Json(json!({"error":"no vector"})),
                };
                Json(json!({"data":[{"embedding":vector}]}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for model in [
            MODEL,
            "empty-embedding",
            "zero-embedding",
            "invalid-embedding",
            "missing-embedding",
        ] {
            let result = test_model(&store, &json!({"id":row["id"],"model":model})).await?;
            assert_eq!(result["success"], model == MODEL, "{model}: {result}");
        }
        server.abort();
        Ok(())
    }
}
