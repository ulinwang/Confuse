use super::fail;
use crate::{
    desktop::required,
    model::now_ns,
    providers::{
        Completion, ORGANIZATION_CONNECTIONS, Provider, bounded_json, metrics, record_completion,
    },
    resources::string_list,
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub(super) fn saved_configuration(
    store: &Store,
    project: &str,
    name: &str,
    input: &Value,
) -> Result<Value> {
    let (namespace, action) = name.split_once('.').context("Missing operation")?;
    let (kind, key) = if namespace == "llmTools" {
        ("llm-tools", "parameters")
    } else {
        ("llm-schemas", "schema")
    };
    if action == "getAll" {
        return Ok(json!(store.resources(project, kind)?));
    }
    let id = if action == "create" {
        None
    } else {
        Some(required(input, "id")?)
    };
    store.transaction(|tx| {
        if let Some(id) = id {
            let exists = tx.query_row("SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND id=?3)",
                rusqlite::params![project,kind,id], |row|row.get::<_,bool>(0))?;
            if !exists {
                return Err(fail("NOT_FOUND", "Saved configuration not found"));
            }
        }
        if action == "delete" {
            tx.execute("DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3", rusqlite::params![project,kind,id])?;
            return Ok(json!({"success":true}));
        }
        let label = required(input, "name")?;
        if label.len() > 128 || !label.bytes().all(|ch|ch.is_ascii_alphanumeric() || b"._-".contains(&ch))
            || input[key].as_object().is_none()
        {
            bail!("Invalid name or schema");
        }
        let duplicate = tx.query_row("SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND name=?3 AND (?4 IS NULL OR id<>?4))",
            rusqlite::params![project,kind,label,id], |row|row.get::<_,bool>(0))?;
        if duplicate {
            return Err(fail("CONFLICT", "A configuration with this name already exists"));
        }
        Store::write_resource(tx, project, kind, json!({
            "id":id,"name":label,"description":input["description"].as_str().unwrap_or_default(), (key):input[key],
        }))
    })
}

const MAX_SSE_BYTES: usize = 2_097_152;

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
        "organizationId": organization_owned.then_some(super::LOCAL_ORGANIZATION),
    })
}

pub(crate) async fn run(store: Store, id: u64, input: Value, outbound: mpsc::Sender<Value>) {
    let mut response_started = false;
    let result = stream(&store, id, &input, &outbound, &mut response_started).await;
    let terminal = match result {
        Ok(()) => json!({"id":id,"stream":"end"}),
        Err(error) if response_started => {
            json!({"id":id,"stream":"error","message":error.to_string()})
        }
        Err(error) => {
            let _ = outbound
                .send(
                    json!({"id":id,"stream":"start","status":400,"contentType":"application/json"}),
                )
                .await;
            let _ = outbound.send(json!({"id":id,"stream":"chunk","chunk":json!({"message":error.to_string()}).to_string()})).await;
            json!({"id":id,"stream":"end"})
        }
    };
    let _ = outbound.send(terminal).await;
}

async fn stream(
    store: &Store,
    id: u64,
    input: &Value,
    outbound: &mpsc::Sender<Value>,
    started: &mut bool,
) -> Result<()> {
    let project = required(input, "projectId")?;
    let params = &input["modelParams"];
    let provider_name = required(params, "provider")?;
    let model = required(params, "model")?;
    let provider = store.provider(project, provider_name)?;
    let messages = input["messages"]
        .as_array()
        .filter(|items| !items.is_empty() && items.len() <= 500)
        .context("Provide 1 to 500 messages")?;
    let tools = input["tools"].as_array().filter(|tools| !tools.is_empty());
    let schema = input["structuredOutputSchema"].as_object();
    if tools.is_some() && schema.is_some() {
        bail!("Select tools or structured output");
    }
    let anthropic = provider.format == "anthropic";
    let upstream_stream = input["streaming"] == true && tools.is_none() && schema.is_none();
    let mut data = json!({"model":model, "stream": upstream_stream, "messages": []});
    let mut normalized = Vec::new();
    let mut system = Vec::new();
    for message in messages {
        let role = required(message, "role")?;
        if !matches!(role, "system" | "developer" | "user" | "assistant" | "tool") {
            bail!("Invalid message role");
        }
        let wire_role = if role == "developer" { "system" } else { role };
        if anthropic && wire_role == "system" {
            system.push(
                message["content"]
                    .as_str()
                    .context("System messages must contain text")?,
            );
            continue;
        }
        let mut wire = json!({"role":wire_role,"content":message["content"]});
        if let Some(calls) = message["toolCalls"].as_array() {
            wire["tool_calls"] = json!(calls.iter().map(|call| json!({
                "id": call["id"], "type":"function", "function":{"name":call["name"],"arguments":call["args"].to_string()},
            })).collect::<Vec<_>>());
        }
        if let Some(call_id) = message["toolCallId"].as_str() {
            wire["tool_call_id"] = json!(call_id);
        }
        normalized.push(wire);
    }
    data["messages"] = json!(normalized);
    for (camel, key) in [
        ("temperature", "temperature"),
        ("maxTokens", "max_tokens"),
        ("topP", "top_p"),
    ] {
        if let Some(value) = params[camel].as_f64() {
            data[key] = json!(value);
        }
    }
    if anthropic {
        if tools.is_some()
            || schema.is_some()
            || messages.iter().any(|message| message["role"] == "tool")
        {
            bail!("This Anthropic connection supports text Playground requests");
        }
        if data["max_tokens"].is_null() {
            data["max_tokens"] = json!(2048);
        }
        if !system.is_empty() {
            data["system"] = json!(system.join("\n"));
        }
    } else {
        if upstream_stream {
            data["stream_options"] = json!({"include_usage":true});
        }
        if let Some(tools) = tools {
            data["tools"] = json!(
                tools
                    .iter()
                    .map(|tool| {
                        if tool["type"] == "function" {
                            tool.clone()
                        } else {
                            json!({"type":"function","function":tool})
                        }
                    })
                    .collect::<Vec<_>>()
            );
        }
        if let Some(schema) = schema {
            data["response_format"] =
                json!({"type":"json_schema","json_schema":{"name":"playground","schema":schema}});
        }
    }
    let start = now_ns();
    let response = provider
        .send_request(
            project,
            if anthropic {
                "messages"
            } else {
                "chat/completions"
            },
            &data,
        )
        .await?;
    let mut text = String::new();
    let mut usage = json!({});
    let mut result = Value::Null;
    if upstream_stream {
        if !response
            .headers()
            .get("content-type")
            .and_then(|header| header.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
        {
            bail!("The model did not return an event stream");
        }
        send_start(outbound, id, "text/plain; charset=utf-8").await?;
        *started = true;
        read_sse(response, outbound, id, &mut text, &mut usage).await?;
    } else {
        let completion = bounded_json(response).await?;
        let message = &completion["choices"][0]["message"];
        if anthropic {
            text = completion["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("");
        } else {
            text = message["content"].as_str().unwrap_or_default().to_owned();
        }
        usage = metrics(&completion["usage"]);
        if tools.is_some() {
            let calls: Vec<_> = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|call| {
                    let arguments: Value =
                        serde_json::from_str(call["function"]["arguments"].as_str()?).ok()?;
                    Some(json!({"id":call["id"],"name":call["function"]["name"],"args":arguments}))
                })
                .collect();
            result =
                json!({"content":text,"tool_calls":calls,"reasoning":message["reasoning_content"]});
        } else if schema.is_none() {
            result = json!({"content":text,"reasoning":message["reasoning_content"]});
        }
    }
    let saved_prompt = input["sourcePrompt"]["name"]
        .as_str()
        .zip(input["sourcePrompt"]["version"].as_i64())
        .map(|(name, version)| store.versioned(project, "prompts", name, Some(version), None))
        .transpose()?
        .flatten();
    record_completion(
        store,
        project,
        Completion {
            source: "Playground",
            name: "Playground".to_owned(),
            model: Some(model.to_owned()),
            input: input["messages"].clone(),
            output: json!(text),
            usage,
            start,
            prompt_name: saved_prompt
                .as_ref()
                .and_then(|row| row["name"].as_str().map(str::to_owned)),
            prompt_version: saved_prompt
                .as_ref()
                .and_then(|row| row["version"].as_i64()),
            ..Default::default()
        },
    )?;
    if !upstream_stream {
        let (content_type, output) = if result.is_null() {
            ("text/plain; charset=utf-8", text)
        } else {
            ("application/json", result.to_string())
        };
        send_start(outbound, id, content_type).await?;
        *started = true;
        outbound
            .send(json!({"id":id,"stream":"chunk","chunk":output}))
            .await?;
    }
    Ok(())
}

async fn send_start(outbound: &mpsc::Sender<Value>, id: u64, content_type: &str) -> Result<()> {
    outbound
        .send(json!({"id":id,"stream":"start","status":200,"contentType":content_type}))
        .await?;
    Ok(())
}

async fn read_sse(
    mut response: reqwest::Response,
    outbound: &mpsc::Sender<Value>,
    id: u64,
    text: &mut String,
    usage: &mut Value,
) -> Result<()> {
    let mut received = 0;
    let mut buffer = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        received += chunk.len();
        if received > MAX_SSE_BYTES {
            bail!("Model response is too large");
        }
        buffer.extend_from_slice(&chunk);
        let Some(last) = buffer.iter().rposition(|byte| *byte == b'\n') else {
            continue;
        };
        let tail = buffer.split_off(last + 1);
        for line in buffer.split(|byte| *byte == b'\n') {
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            let data = std::str::from_utf8(data)?.trim();
            if data == "[DONE]" {
                return Ok(());
            }
            let event: Value = serde_json::from_str(data)?;
            if let Some(error) = event["error"]["message"].as_str() {
                bail!("Model stream: {error}");
            }
            let mapped = metrics(event.get("usage").unwrap_or(&event["message"]["usage"]));
            if let Some(next) = mapped.as_object()
                && let Some(current) = usage.as_object_mut()
            {
                current.extend(next.clone());
            }
            if let Some(token) = event["choices"][0]["delta"]["content"]
                .as_str()
                .or_else(|| event["delta"]["text"].as_str())
            {
                text.push_str(token);
                outbound
                    .send(json!({"id":id,"stream":"chunk","chunk":token}))
                    .await?;
            }
        }
        buffer = tail;
    }
    if !buffer.is_empty() {
        bail!("Model stream finished mid-event");
    }
    Ok(())
}
