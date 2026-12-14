use crate::{
    model::now_ns,
    providers::{Completion, bounded_json, capture_chat_tools, metrics, record_completion},
    shared::{fail, required},
    store::Store,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub(crate) fn saved_configuration(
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
    for (camel, key) in [("temperature", "temperature"), ("topP", "top_p")] {
        if let Some(value) = params[camel].as_f64() {
            data[key] = json!(value);
        }
    }
    if !params["maxTokens"].is_null() {
        let limit = params["maxTokens"]
            .as_u64()
            .filter(|limit| *limit > 0)
            .context("maxTokens must be a positive integer")?;
        data["max_tokens"] = json!(limit);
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
    let mut metadata = Value::Null;
    let mut tool_output = None;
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
            let raw = &message["tool_calls"];
            capture_chat_tools(&mut metadata, &data["tools"], raw);
            if raw.as_array().is_some_and(|calls| !calls.is_empty()) {
                tool_output = Some(json!({"role":"assistant", "content":text, "tool_calls":raw}));
            }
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
            output: tool_output.unwrap_or_else(|| json!(text)),
            metadata,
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

pub(crate) async fn complete(store: &Store, project: &str, payload: &Value) -> Result<Value> {
    let provider = store.provider(project, required(payload, "provider")?)?;
    let mut prompt = payload["prompt"].clone();
    let name = payload["promptName"]
        .as_str()
        .filter(|name| !name.is_empty());
    let mut version = None;
    if let Some(name) = name {
        let saved = store
            .versioned(
                project,
                "prompts",
                name,
                payload["promptVersion"].as_i64(),
                payload["promptVersion"]
                    .as_i64()
                    .is_none()
                    .then_some("latest"),
            )?
            .context("Prompt version unavailable")?;
        version = saved["version"].as_i64();
        prompt = saved["prompt"].clone();
    }
    let messages = crate::prompts::render_messages(&prompt, &payload["variables"])?;
    let input = if prompt.is_string() {
        messages[0]["content"].clone()
    } else {
        json!(messages)
    };
    let start = now_ns();
    let model = payload["model"]
        .as_str()
        .unwrap_or(&provider.model)
        .to_owned();
    let (output, usage) = provider
        .complete_messages(project, Some(&model), &messages, &payload["modelParams"])
        .await?;
    let trace = record_completion(
        store,
        project,
        Completion {
            source: "Playground",
            name: "Playground".to_owned(),
            model: Some(model),
            input,
            output: json!(output),
            usage: usage.clone(),
            start,
            prompt_name: name.map(str::to_owned),
            prompt_version: version,
            ..Default::default()
        },
    )?;
    Ok(json!({"output":output,"traceId":trace,"usage":usage}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};

    #[tokio::test]
    async fn tool_only_reply_is_visible_to_evaluators_and_keeps_the_playground_contract()
    -> Result<()> {
        let store = Store::memory()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        store.configure_provider(
            "local",
            json!({"name":"fixture","format":"openai",
            "baseUrl":format!("http://{}/v1",listener.local_addr()?),"model":"fixture"}),
        )?;
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["max_tokens"].as_u64(), Some(96));
                Json(
                    json!({"choices":[{"message":{"content":null,"reasoning_content":"private",
                "tool_calls":[{"id":"one","type":"function","function":{
                    "name":"classify","arguments":"{\"label\":\"git\"}"}}]}}]}),
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (out, mut rx) = mpsc::channel(4);
        let mut input = json!({"projectId":"local",
            "modelParams":{"model":"fixture","provider":"fixture","maxTokens":96},
            "messages":[{"role":"user","content":"Classify."}],
            "tools":[{"name":"classify","parameters":{"type":"object"}}]});
        run(store.clone(), 1, input.clone(), out.clone()).await;
        server.abort();
        assert_eq!(rx.recv().await.unwrap()["status"], 200);
        let chunk = rx.recv().await.unwrap();
        let body: Value = serde_json::from_str(chunk["chunk"].as_str().unwrap())?;
        assert_eq!(
            body["tool_calls"][0],
            json!({"id":"one","name":"classify","args":{"label":"git"}})
        );
        let (observations, count) = store.observations("local", None, Some("GENERATION"), 2, 0)?;
        assert_eq!(count, 1);
        let obs = &observations[0];
        assert_eq!(obs.output["tool_calls"][0]["function"]["name"], "classify");
        assert!(obs.output.get("reasoning_content").is_none());
        assert_eq!(obs.metadata["tools"][0]["function"]["name"], "classify");
        assert_eq!(obs.metadata["toolCalls"][0]["arguments"]["label"], "git");
        for invalid in [json!(0), json!(-1), json!(1.5)] {
            input["modelParams"]["maxTokens"] = invalid;
            let error = stream(&store, 2, &input, &out, &mut false)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "maxTokens must be a positive integer");
        }
        Ok(())
    }
}
