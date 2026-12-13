use super::{
    Recording, budgets, recording,
    routing::{Catalog, RouteError, Selection},
};
use crate::{
    api::{Failure, read_body},
    model::now_ns,
    providers::{Completion, metrics, record_completion},
    store::Store,
};
use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};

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
    if route == "chat/completions" && payload["stream"] == true {
        if !payload["stream_options"].is_object() {
            payload["stream_options"] = json!({});
        }
        payload["stream_options"]["include_usage"] = json!(true);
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
    let shape = content_type.to_str().unwrap_or_default().to_owned();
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
        let mut collected=Vec::new();
        let mut broken=false;
        while let Some(next)=upstream.next().await {
            match next {
                Ok(bytes)=>{
                    if capture && collected.len()<RESPONSE_CAP {
                        let keep=(RESPONSE_CAP-collected.len()).min(bytes.len());
                        collected.extend_from_slice(&bytes[..keep]);
                    }
                    yield Ok::<_,std::io::Error>(bytes);
                }
                Err(error)=>{broken=true;yield Err(std::io::Error::other(error));break;}
            }
        }
        if capture {
            let (output,usage)=if shape.starts_with("text/event-stream") {
                capture_sse(&collected)
            }else{
                let data:Value=serde_json::from_slice(&collected).unwrap_or_default();
                let use_metrics=metrics(&data["usage"]);
                (data,use_metrics)
            };
            let error=if broken{Some("Provider response interrupted".to_owned())}else{start_record.error};
            let output=if capture_content {output} else {Value::Null};
            let _=record_completion(&store,&project_id,Completion{output,usage,error,..start_record});
            if key.workspace_connections {
                let _ = budgets::notify(&store,&project_id,&key.id,key.service_account);
            }
        }
    };
    Ok((
        StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
        [(header::CONTENT_TYPE, content_type)],
        Body::from_stream(stream),
    )
        .into_response())
}

fn capture_sse(bytes: &[u8]) -> (Value, Value) {
    let data = String::from_utf8_lossy(bytes);
    let mut text = String::new();
    let mut usage = Map::new();
    for line in data.lines().filter_map(|line| line.strip_prefix("data:")) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(delta) = event["choices"][0]["delta"]["content"]
            .as_str()
            .or_else(|| event["delta"]["text"].as_str())
            .or_else(|| event["delta"].as_str())
        {
            text.push_str(delta);
        }
        for item in [
            &event["usage"],
            &event["message"]["usage"],
            &event["response"]["usage"],
        ] {
            if let Value::Object(value) = metrics(item) {
                usage.extend(value);
            }
        }
    }
    (json!(text), Value::Object(usage))
}
