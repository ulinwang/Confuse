use super::{ORGANIZATION_CONNECTIONS, Provider};
use crate::{
    resources::string_list,
    shared::{LOCAL_ORGANIZATION, fail, required},
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub(crate) async fn connection(
    store: &Store,
    project: &str,
    name: &str,
    input: &Value,
) -> Result<Value> {
    let (namespace, action) = name
        .split_once('.')
        .context("Missing connection operation")?;
    let (owner, kind) = if namespace == "organizationLlmApiKey" {
        (DEFAULT_PROJECT, ORGANIZATION_CONNECTIONS)
    } else {
        (project, "llm-connections")
    };
    match action {
        "effective" => {
            let rows = store.effective_providers(project)?;
            Ok(json!({"data":rows.into_iter().map(wire).collect::<Vec<_>>() }))
        }
        "all" => {
            let rows = store.resources(owner, kind)?;
            Ok(
                json!({"totalCount":rows.len(),"data":rows.into_iter().map(wire).collect::<Vec<_>>() }),
            )
        }
        "inherited" => {
            let project_rows = store.resources(project, "llm-connections")?;
            let rows = store
                .resources(DEFAULT_PROJECT, ORGANIZATION_CONNECTIONS)?
                .into_iter()
                .map(|row| {
                    let overridden = project_rows
                        .iter()
                        .any(|project_row| project_row["name"] == row["name"]);
                    let mut row = wire(row);
                    row["overriddenByProject"] = json!(overridden);
                    row
                })
                .collect::<Vec<_>>();
            Ok(json!(rows))
        }
        "create" | "update" => {
            let resource = provider_resource(store, owner, kind, input, action == "update")?;
            Ok(wire(store.configure_provider_for(owner, kind, resource)?))
        }
        "test" | "testUpdate" => {
            let result: Result<()> = async {
                let mut data =
                    provider_resource(store, owner, kind, input, action == "testUpdate")?;
                if data["id"].is_null() {
                    data["id"] = json!("test");
                }
                data["scope"] = json!(if kind == ORGANIZATION_CONNECTIONS {
                    "organization"
                } else {
                    "project"
                });
                let provider = Provider::from_value(&data)?;
                provider
                    .test_connection(owner, data["apiKey"].as_str().filter(|key| !key.is_empty()))
                    .await
            }
            .await;
            Ok(match result {
                Ok(()) => json!({"success":true}),
                Err(error) => json!({"success":false,"error":error.to_string()}),
            })
        }
        "delete" => {
            if !store.remove_provider_for(owner, kind, required(input, "id")?)? {
                return Err(fail("NOT_FOUND", "Connection not found"));
            }
            Ok(json!({ "success": true }))
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn provider_resource(
    store: &Store,
    project: &str,
    kind: &str,
    input: &Value,
    update: bool,
) -> Result<Value> {
    let adapter = required(input, "adapter")?;
    let (endpoint, model) = match adapter {
        "openai" => ("https://api.openai.com/v1", "gpt-5-mini"),
        "anthropic" => ("https://api.anthropic.com/v1", "claude-sonnet-4-6"),
        _ => bail!("Choose an OpenAI-compatible or Anthropic connection"),
    };
    let id = if update {
        Some(required(input, "id")?)
    } else {
        None
    };
    let original = id
        .map(|id| store.resource(project, kind, id))
        .transpose()?
        .flatten()
        .filter(|row| row["id"].as_str() == id);
    if id.is_some() && original.is_none() {
        return Err(fail("NOT_FOUND", "Connection not found"));
    }
    let provider = required(input, "provider")?.trim();
    if input["extraHeaders"]
        .as_object()
        .is_some_and(|headers| !headers.is_empty())
    {
        bail!("Additional provider headers are unavailable in this workspace");
    }
    if provider.is_empty() || provider.len() > 128 || provider.contains([':', '\0']) {
        bail!("Invalid provider name");
    }
    if store
        .resources(project, kind)?
        .iter()
        .any(|row| row["name"] == provider && row["id"].as_str() != id)
    {
        return Err(fail("CONFLICT", "Connection name already exists"));
    }
    let proposed_type_conflict = |row: &Value| row["name"] == provider && row["format"] != adapter;
    let incompatible = if kind == ORGANIZATION_CONNECTIONS {
        let mut incompatible = false;
        for project in store.projects()? {
            if store
                .resources(&project.id, "llm-connections")?
                .iter()
                .any(proposed_type_conflict)
            {
                incompatible = true;
                break;
            }
        }
        incompatible
    } else {
        store
            .resources(DEFAULT_PROJECT, ORGANIZATION_CONNECTIONS)?
            .iter()
            .any(proposed_type_conflict)
    };
    if incompatible {
        bail!("Project and organization connections with the same name need the same adapter");
    }
    let custom_models = string_list(
        input
            .get("customModels")
            .or_else(|| original.as_ref()?.get("customModels"))
            .unwrap_or(&Value::Null),
    );
    let primary = custom_models
        .first()
        .map(String::as_str)
        .or_else(|| original.as_ref()?.get("model")?.as_str())
        .unwrap_or(model);
    let base_url = match input.get("baseURL") {
        Some(value) => value
            .as_str()
            .filter(|url| !url.is_empty())
            .unwrap_or(endpoint),
        None => original
            .as_ref()
            .and_then(|row| row["baseUrl"].as_str())
            .unwrap_or(endpoint),
    };
    let has_key = original.as_ref().is_some_and(|row| row["hasKey"] == true);
    let data = json!({
            "id":id,"name": provider, "format": adapter, "baseUrl":base_url,
            "model": primary, "customModels": custom_models, "apiKey": input["secretKey"],
            "withDefaultModels": input["withDefaultModels"].as_bool()
                .or_else(|| original.as_ref()?.get("withDefaultModels")?.as_bool()).unwrap_or(true),
            "embeddingModel": original.as_ref().and_then(|row| row["embeddingModel"].as_str()),
            "hasKey":has_key,
            "credentialVersion": original.as_ref().and_then(|row| row["credentialVersion"].as_str()),
    });
    if has_key
        && input["secretKey"].as_str().is_none_or(str::is_empty)
        && let Some(original) = &original
    {
        let previous = Provider::from_value(original)?;
        let candidate = Provider::from_value(&data)?;
        if previous.format != candidate.format
            || previous.endpoint("")? != candidate.endpoint("")?
        {
            bail!("Re-enter the credential before changing the model endpoint");
        }
    }
    Ok(data)
}

fn wire(row: Value) -> Value {
    let mut models = string_list(&row["customModels"]);
    for field in ["model", "embeddingModel"] {
        if let Some(model) = row[field].as_str().filter(|value| !value.is_empty())
            && !models.iter().any(|existing| existing == model)
        {
            models.push(model.to_owned());
        }
    }
    let organization_owned = row["scope"] == "organization";
    json!({
        "id": row["id"], "projectId": (!organization_owned).then_some(&row["projectId"]), "provider": row["name"], "adapter": row["format"],
        "baseURL": row["baseUrl"], "customModels": models, "withDefaultModels": row["withDefaultModels"].as_bool().unwrap_or(false),
        "createdAt": row["createdAt"], "updatedAt": row["updatedAt"], "displaySecretKey": if row["hasKey"] == true { "••••" } else { "" },
        "extraHeaderKeys": row["extraHeaders"].as_object().into_iter().flatten().map(|(name,_)|name).collect::<Vec<_>>(),
        "scope": row["scope"].as_str().unwrap_or("project"),
        "organizationId": organization_owned.then_some(LOCAL_ORGANIZATION),
    })
}
