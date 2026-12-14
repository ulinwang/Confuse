use super::{
    Recording, budgets, recording,
    routing::{Catalog, RouteError, Selection},
};
use crate::{
    api::{Failure, read_body},
    model::now_ns,
    providers::{Completion, capture_chat_tools, metrics, record_completion},
    store::Store,
};
use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const RESPONSE_CAP: usize = 1_048_576;

impl From<RouteError> for Failure {
    fn from(error: RouteError) -> Self {
        match error {
            RouteError::Invalid(message) => Self::bad(message),
            RouteError::Forbidden(message) => Self::forbidden(message),
            RouteError::Config(error) => Self::from(error),
        }
    }
}

pub(crate) async fn gateway(
    store: &Store,
    method: Method,
    format: &str,
    route: &str,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, Failure> {
    let accepted = match format {
        "openai" => matches!(
            route,
            "responses"
                | "responses/compact"
                | "chat/completions"
                | "decisions"
                | "embeddings"
                | "models"
        ),
        "anthropic" => matches!(route, "messages" | "messages/count_tokens" | "models"),
        _ => false,
    };
    if !accepted
        || (route == "models" && method != Method::GET)
        || (route != "models" && method != Method::POST)
    {
        return Err(Failure::missing());
    }
    let key = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .ok_or_else(Failure::unauthorized)?;
    let key = store.gateway_key(key)?.ok_or_else(Failure::unauthorized)?;
    let mode = recording(store, key.workspace_connections)
        .map_err(|_| Failure::bad("Configure the AI Gateway before using this key"))?;
    let catalog = Catalog::load(store, &key)?;
    if route == "models"
        && let Some(models) = catalog.models(format)
    {
        let rows = models.into_iter().map(|id| if format == "anthropic" {
            json!({"id":id,"type":"model","display_name":id,"created_at":"1970-01-01T00:00:00Z"})
        } else {
            json!({"id":id,"object":"model","created":0,"owned_by":"confuse"})
        }).collect::<Vec<_>>();
        let body = if format == "anthropic" {
            json!({"data":rows,"has_more":false,"first_id":rows.first().map(|item|&item["id"]),"last_id":rows.last().map(|item|&item["id"])})
        } else {
            json!({"object":"list","data":rows})
        };
        return Ok(axum::Json(body).into_response());
    }
    let bytes = read_body(body, headers).await?;
    let mut payload: Value = if method == Method::POST {
        serde_json::from_slice(&bytes).map_err(|_| Failure::bad("Expected JSON request"))?
    } else {
        Value::Null
    };
    let Selection {
        provider,
        credentials_project,
        model,
        provider_name,
    } = catalog.select(format, &mut payload)?;
    let project = key.project;
    if route == "chat/completions" {
        provider.normalize_chat_limit(&mut payload);
        if payload["stream"] == true {
            if !payload["stream_options"].is_object() {
                payload["stream_options"] = json!({});
            }
            payload["stream_options"]["include_usage"] = json!(true);
        }
    }
    let start = now_ns();
    if key.workspace_connections
        && route != "models"
        && budgets::exceeded(store, &key.id, key.service_account)?
    {
        return Err(Failure::rate_limited(
            "The AI Gateway spending limit has been reached",
        ));
    }
    let capture = mode != Recording::None && !matches!(route, "models" | "messages/count_tokens");
    let capture_content = mode == Recording::Full;
    let metadata = json!({"aiGatewayKeyId":key.id,"gatewayConnectionId":provider.id,
        "gatewayWorkspaceKey":key.workspace_connections,
        "aiGatewayKeyOwnerUserId":(!key.service_account).then_some("confuse-local"),
        "gatewayConnectionName":provider.name,"gatewayProvider":provider_name,"gatewayFormat":format});
    let model_parameters = if let Some(tier) = payload["service_tier"].as_str() {
        json!({"service_tier":tier})
    } else {
        Value::Null
    };
    let reply = match provider
        .relay_request(
            &credentials_project,
            route,
            (method == Method::POST).then_some(&payload),
        )
        .await
        .map_err(|error| Failure::forbidden(error.to_string()))?
        .send()
        .await
    {
        Ok(reply) => reply,
        Err(_) => {
            if capture {
                store.mark_gateway_key_used(&key.id)?;
                let _ = record_completion(
                    store,
                    &project,
                    Completion {
                        source: "Gateway",
                        name: route.to_owned(),
                        model,
                        input: if capture_content {
                            payload
                        } else {
                            Value::Null
                        },
                        metadata,
                        model_parameters,
                        start,
                        error: Some("Model provider could not be reached".to_owned()),
                        ..Default::default()
                    },
                );
            }
            return Err(Failure::bad("Model provider could not be reached"));
        }
    };
    let status = reply.status();
    let content_type = reply
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or(header::HeaderValue::from_static("application/json"));
    let event_stream = content_type
        .to_str()
        .unwrap_or_default()
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"));
    if capture {
        store.mark_gateway_key_used(&key.id)?;
    }
    let start_record = Completion {
        source: "Gateway",
        name: route.to_owned(),
        model,
        input: if capture_content {
            payload
        } else {
            Value::Null
        },
        metadata,
        model_parameters,
        start,
        error: (!status.is_success()).then(|| format!("Provider HTTP {}", status.as_u16())),
        ..Default::default()
    };
    let project_id = project.clone();
    let store = store.clone();
    let mut upstream = reply.bytes_stream();
    let stream = async_stream::stream! {
        let mut collected = Vec::new();
        let mut sse = (capture && event_stream).then(SseCapture::default);
        let mut received = 0_usize;
        let mut interrupted = None;
        while let Some(next) = upstream.next().await {
            match next {
                Ok(bytes) => {
                    if capture {
                        received = received.saturating_add(bytes.len());
                        if let Some(stream) = &mut sse {
                            stream.push(&bytes, capture_content && received <= RESPONSE_CAP);
                        } else if received <= RESPONSE_CAP {
                            collected.extend_from_slice(&bytes);
                        }
                    }
                    yield Ok::<_, std::io::Error>(bytes);
                }
                Err(error) => {
                    interrupted = Some(error);
                    break;
                }
            }
        }
        if capture {
            let mut record = start_record;
            let truncated = received > RESPONSE_CAP;
            let (output, usage, failed) = if let Some(stream) = sse {
                stream.finish(capture_content && !truncated)
            } else if truncated {
                (Value::Null, json!({}), false)
            } else {
                let data: Value = serde_json::from_slice(&collected).unwrap_or_default();
                let usage = metrics(&data["usage"]);
                let failed = !data["error"].is_null();
                (data, usage, failed)
            };
            record.usage = usage;
            if interrupted.is_some() {
                record.error = Some("Provider response interrupted".to_owned());
            } else if failed && record.error.is_none() {
                record.error = Some("Provider reported an error".to_owned());
            }
            if truncated {
                record.metadata["gatewayResponseTruncated"] = json!(true);
            }
            if capture_content {
                if !truncated && interrupted.is_none() && !failed {
                    record.output = output;
                }
                if record.name == "chat/completions" {
                    let calls = record.output.get("tool_calls")
                        .unwrap_or(&record.output["choices"][0]["message"]["tool_calls"]);
                    capture_chat_tools(&mut record.metadata, &record.input["tools"], calls);
                }
            }
            let _ = record_completion(&store, &project_id, record);
            if key.workspace_connections {
                let _ = budgets::notify(&store, &project_id, &key.id, key.service_account);
            }
        }
        // The HTTP consumer may drop the stream immediately after the first error.
        if let Some(error) = interrupted {
            yield Err(std::io::Error::other(error));
        }
    };
    Ok((
        StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
        [(header::CONTENT_TYPE, content_type)],
        Body::from_stream(stream),
    )
        .into_response())
}

#[derive(Default)]
struct ToolDelta {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct SseCapture {
    pending: Vec<u8>,
    skip_line: bool,
    text: String,
    usage: Map<String, Value>,
    calls: BTreeMap<u64, ToolDelta>,
    failed: bool,
}

impl SseCapture {
    // SSE usage often arrives last. Bound the unfinished line separately so
    // exceeding the output cap cannot discard later usage or error events.
    fn push(&mut self, bytes: &[u8], content: bool) {
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.pending.len() + part.len() > RESPONSE_CAP {
                self.skip_line = true;
            }
            if !self.skip_line {
                self.pending.extend_from_slice(part);
            }
            if part.ends_with(b"\n") {
                self.line(content);
                self.pending.clear();
                self.skip_line = false;
            }
        }
    }

    fn line(&mut self, content: bool) {
        if self.skip_line {
            return;
        }
        let Some(line) = self.pending.strip_prefix(b"data:") else {
            return;
        };
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        self.failed |= !event["error"].is_null()
            || matches!(event["type"].as_str(), Some("error" | "response.failed"));
        for item in [
            &event["usage"],
            &event["message"]["usage"],
            &event["response"]["usage"],
        ] {
            if let Value::Object(value) = metrics(item) {
                self.usage.extend(value);
            }
        }
        if !content {
            return;
        }
        if let Some(delta) = event["choices"][0]["delta"]["content"]
            .as_str()
            .or_else(|| event["delta"]["text"].as_str())
            .or_else(|| {
                // Responses also sends reasoning and function arguments as
                // string deltas. Only assistant text belongs in this field.
                (event["type"] == "response.output_text.delta")
                    .then(|| event["delta"].as_str())
                    .flatten()
            })
        {
            self.text.push_str(delta);
        }
        if let Some(parts) = event["choices"][0]["delta"]["tool_calls"].as_array() {
            for part in parts {
                let index = part["index"].as_u64().unwrap_or(0);
                let call = self.calls.entry(index).or_default();
                if let Some(id) = part["id"].as_str() {
                    id.clone_into(&mut call.id);
                }
                let function = &part["function"];
                call.name
                    .push_str(function["name"].as_str().unwrap_or_default());
                call.arguments
                    .push_str(function["arguments"].as_str().unwrap_or_default());
            }
        }
    }

    fn finish(mut self, content: bool) -> (Value, Value, bool) {
        self.line(content);
        let output = if !content {
            Value::Null
        } else if self.calls.is_empty() {
            Value::String(self.text)
        } else {
            let calls: Vec<_> = self
                .calls
                .into_iter()
                .map(|(index, c)| {
                    json!({
                        "index":index,"id":c.id,"type":"function",
                        "function":{"name":c.name,"arguments":c.arguments}
                    })
                })
                .collect();
            json!({"role":"assistant","content":self.text,"tool_calls":calls})
        };
        (output, Value::Object(self.usage), self.failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::Request, routing::post};
    use tower::ServiceExt;

    async fn relay(
        provider: Router,
        mode: &str,
    ) -> anyhow::Result<(Store, Response, tokio::task::JoinHandle<()>)> {
        let store = Store::memory()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        store.configure_provider(
            "local",
            json!({"name":"fixture","format":"openai",
                "baseUrl":format!("http://{}/v1",listener.local_addr()?),"model":"fixture"}),
        )?;
        crate::gateway::request(
            &store,
            "aiGateway.updateConfig",
            &json!({"defaultIngestionProjectId":"local","ingestionMode":mode}),
        )?;
        let key =
            crate::gateway::request(&store, "aiGateway.createApiKey", &json!({"name":"fixture"}))?;
        let server = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
        let request = Request::post("/openai/v1/chat/completions")
            .header("x-api-key", key["secretKey"].as_str().unwrap())
            .body(Body::from(
                json!({"model":"fixture","stream":true,
                "messages":[{"role":"user","content":"private"}],
                "tools":[{"type":"function","function":{"name":"private"}}]})
                .to_string(),
            ))?;
        let response = crate::api::router(store.clone()).oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok((store, response, server))
    }

    #[tokio::test]
    async fn oversized_sse_forwards_every_byte_and_keeps_late_usage_and_errors()
    -> anyhow::Result<()> {
        let delta = json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"function":{"name":"private","arguments":"{"}}
        ]}}]});
        let body = format!(
            "data: {delta}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\n",
            "x".repeat(RESPONSE_CAP),
            json!({"usage":{"prompt_tokens":7,"completion_tokens":4}}),
            json!({"error":{"message":"private"}}),
        );
        let stream = body.clone();
        let provider = Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                (
                    [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    stream,
                )
            }),
        );
        for mode in ["FULL", "USAGE"] {
            let (store, response, server) = relay(provider.clone(), mode).await?;
            let bytes = axum::body::to_bytes(response.into_body(), body.len()).await?;
            server.abort();
            assert!(bytes.as_ref() == body.as_bytes());
            let (rows, count) = store.observations("local", None, None, 2, 0)?;
            assert_eq!(count, 1);
            let row = &rows[0];
            assert_eq!(row.level, "ERROR");
            assert_eq!(row.usage["input"], 7);
            assert_eq!(row.usage["output"], 4);
            assert_eq!(row.metadata["gatewayResponseTruncated"], true);
            assert!(row.output.is_null() && row.metadata.get("toolCalls").is_none());
            if mode == "USAGE" {
                assert!(!serde_json::to_string(row)?.contains("private"));
            } else {
                assert_eq!(row.metadata["tools"][0]["function"]["name"], "private");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn oversized_json_is_relayed_without_recording_partial_content() -> anyhow::Result<()> {
        let body = json!({"choices":[{"message":{"content":"x".repeat(RESPONSE_CAP)}}]});
        let expected = body.to_string();
        let provider = Router::new().route(
            "/v1/chat/completions",
            post(move || async move { axum::Json(body) }),
        );
        let (store, response, server) = relay(provider, "FULL").await?;
        let bytes = axum::body::to_bytes(response.into_body(), expected.len()).await?;
        server.abort();
        assert!(bytes.as_ref() == expected.as_bytes());
        let (rows, count) = store.observations("local", None, None, 2, 0)?;
        assert_eq!(count, 1);
        assert_eq!(rows[0].metadata["gatewayResponseTruncated"], true);
        assert!(rows[0].output.is_null() && rows[0].metadata.get("toolCalls").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn interrupted_response_is_recorded_before_the_consumer_drops_the_error()
    -> anyhow::Result<()> {
        let ready = std::sync::Arc::new(tokio::sync::Notify::new());
        let signal = ready.clone();
        let provider = Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                let body = Body::from_stream(async_stream::stream! {
                    yield Ok::<_, std::io::Error>("data: {\"usage\":{\"prompt_tokens\":7}}\n\n");
                    signal.notified().await;
                    yield Err(std::io::Error::other("disconnected"));
                });
                ([(header::CONTENT_TYPE, "text/event-stream")], body)
            }),
        );
        let (store, response, server) = relay(provider, "USAGE").await?;
        let mut stream = response.into_body().into_data_stream();
        assert!(stream.next().await.unwrap().is_ok());
        ready.notify_one();
        assert!(stream.next().await.unwrap().is_err());
        drop(stream);
        server.abort();
        let (rows, count) = store.observations("local", None, None, 2, 0)?;
        assert_eq!(count, 1);
        assert_eq!(rows[0].level, "ERROR");
        assert_eq!(rows[0].usage["input"], 7);
        Ok(())
    }

    #[test]
    fn responses_stream_keeps_only_assistant_text_and_final_usage() {
        let mut capture = SseCapture::default();
        for event in [
            json!({"type":"response.reasoning_text.delta","delta":"internal"}),
            json!({"type":"response.function_call_arguments.delta","delta":"args"}),
            json!({"type":"response.output_text.delta","delta":"answer"}),
            json!({"type":"response.completed","response":{"usage":{
                "input_tokens":17,"output_tokens":2,"input_tokens_details":{"cached_tokens":4}
            }}}),
        ] {
            capture.push(format!("data: {event}\n\n").as_bytes(), true);
        }
        let (output, usage, failed) = capture.finish(true);
        assert!(!failed);
        assert_eq!(output, "answer");
        assert_eq!(usage, json!({"input":17,"output":2,"input_cached":4}));
    }

    #[test]
    fn interleaved_tool_deltas_preserve_arguments_text_and_usage() {
        let events = [
            json!({"choices":[{"delta":{"content":"checking","tool_calls":[
                {"index":1,"id":"b","function":{"name":"second","arguments":"{"}},
                {"index":0,"id":"a","function":{"name":"first","arguments":"{\"label\""}}
            ]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"function":{"arguments":":\"git\"}"}},
                {"index":1,"function":{"arguments":"}"}}
            ]}}]}),
            json!({"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":2}}),
        ];
        let sse = events.map(|event| format!("data: {event}\n\n")).concat();
        let mut capture = SseCapture::default();
        for chunk in sse.as_bytes().chunks(7) {
            capture.push(chunk, true);
        }
        let (output, usage, failed) = capture.finish(true);
        assert!(!failed);
        assert_eq!(output["content"], "checking");
        assert_eq!(usage["input"], 7);
        assert_eq!(usage["output"], 2);
        let mut metadata = json!({"gatewayProvider":"fixture"});
        capture_chat_tools(&mut metadata, &Value::Null, &output["tool_calls"]);
        assert_eq!(metadata["gatewayProvider"], "fixture");
        assert_eq!(
            metadata["toolCalls"],
            json!([
                {"id":"a","type":"function","name":"first","arguments":{"label":"git"},"index":0},
                {"id":"b","type":"function","name":"second","arguments":{},"index":1}
            ])
        );
    }
}
