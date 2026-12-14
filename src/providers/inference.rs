use super::Provider;
use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde_json::{Map, Value, json};
use std::time::Duration;

const RESPONSE_CAP: usize = 1_048_576;

#[derive(Debug)]
pub(crate) struct TruncatedCompletion;

impl std::fmt::Display for TruncatedCompletion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Model output was truncated")
    }
}

impl std::error::Error for TruncatedCompletion {}

fn output_limit(parameters: &Value) -> Result<Option<u64>> {
    match &parameters["max_tokens"] {
        Value::Null => Ok(None),
        value => value
            .as_u64()
            .filter(|n| *n > 0)
            .map(Some)
            .context("max_tokens must be a positive integer"),
    }
}

impl Provider {
    async fn with_key(
        &self,
        project: &str,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder> {
        let key = self.key(project).await?;
        Ok(self.authenticate(builder, key.as_deref()))
    }

    fn authenticate(
        &self,
        builder: reqwest::RequestBuilder,
        key: Option<&str>,
    ) -> reqwest::RequestBuilder {
        if self.format == "anthropic" {
            let builder = builder.header("anthropic-version", "2023-06-01");
            if let Some(key) = key {
                builder.header("x-api-key", key)
            } else {
                builder
            }
        } else if let Some(key) = key {
            builder.bearer_auth(key)
        } else {
            builder
        }
    }

    /// Build authenticated requests only for routes on this provider's own endpoint.
    pub(crate) async fn relay_request(
        &self,
        project: &str,
        route: &str,
        payload: Option<&Value>,
    ) -> Result<reqwest::RequestBuilder> {
        let url = self.endpoint(route)?;
        let request = match payload {
            Some(payload) => client()?.post(url).json(payload),
            None => client()?.get(url),
        };
        self.with_key(project, request).await
    }

    pub(crate) async fn list_models(
        &self,
        project: &str,
        credential: Option<&str>,
    ) -> Result<(u16, Vec<String>)> {
        let request = client()?
            .get(self.endpoint("models")?)
            .timeout(Duration::from_secs(15));
        let request = if let Some(secret) = credential {
            self.authenticate(request, Some(secret))
        } else {
            self.with_key(project, request).await?
        };
        let response = request.send().await?;
        let status = response.status();
        if !status.is_success() {
            return Ok((status.as_u16(), Vec::new()));
        }
        let body = bounded_json(response).await?;
        let entries = body["data"]
            .as_array()
            .context("Model catalog response is missing its data array")?;
        let ids = entries
            .iter()
            .filter_map(|entry| entry["id"].as_str())
            .filter(|id| !id.is_empty() && id.len() <= 500)
            .map(str::to_owned)
            .collect();
        Ok((status.as_u16(), ids))
    }

    async fn send(&self, project: &str, route: &str, value: &Value) -> Result<Value> {
        bounded_json(self.send_request(project, route, value).await?).await
    }

    pub(crate) async fn send_request(
        &self,
        project: &str,
        route: &str,
        value: &Value,
    ) -> Result<reqwest::Response> {
        self.send_request_with_credential(project, route, value, None, || Ok(()))
            .await
    }

    async fn send_request_with_credential(
        &self,
        project: &str,
        route: &str,
        value: &Value,
        credential: Option<&str>,
        before_send: impl FnOnce() -> Result<()> + Send,
    ) -> Result<reqwest::Response> {
        let request = client()?.post(self.endpoint(route)?).json(value);
        let request = match credential {
            Some(key) => self
                .authenticate(request, Some(key))
                .timeout(Duration::from_secs(20)),
            None => self.with_key(project, request).await?,
        };
        before_send()?;
        let response = request.send().await?;
        if !response.status().is_success() {
            bail!("{} returned HTTP {}", self.name, response.status().as_u16());
        }
        Ok(response)
    }

    pub async fn complete(
        &self,
        project: &str,
        model: Option<&str>,
        prompt: &str,
    ) -> Result<(String, Value)> {
        self.complete_messages(
            project,
            model,
            &[json!({"role":"user","content":prompt})],
            &Value::Null,
        )
        .await
    }

    pub(crate) async fn complete_messages(
        &self,
        project: &str,
        model: Option<&str>,
        messages: &[Value],
        parameters: &Value,
    ) -> Result<(String, Value)> {
        self.complete_messages_checked(project, model, messages, parameters, || Ok(()))
            .await
    }

    pub(crate) async fn complete_messages_checked(
        &self,
        project: &str,
        model: Option<&str>,
        messages: &[Value],
        parameters: &Value,
        before_send: impl FnOnce() -> Result<()> + Send,
    ) -> Result<(String, Value)> {
        let (route, body) = self.completion_request(model, messages, parameters)?;
        let response = self
            .send_request_with_credential(project, route, &body, None, before_send)
            .await?;
        self.completion_result(bounded_json(response).await?, false)
    }

    pub(crate) async fn complete_json_text(
        &self,
        project: &str,
        messages: &[Value],
        max_tokens: Option<u64>,
    ) -> Result<String> {
        let parameters = max_tokens.map_or(Value::Null, |limit| json!({"max_tokens": limit}));
        let (text, _) = self
            .complete_with_credential(project, None, messages, &parameters, None, true)
            .await?;
        Ok(text)
    }

    pub(crate) async fn test_connection(
        &self,
        project: &str,
        credential: Option<&str>,
    ) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(22), async {
            if self.format == "openai" && Self::is_embedding_model(&self.model) {
                return self.test_embedding(project, &self.model, credential).await;
            }
            self.complete_with_credential(
                project,
                None,
                &[json!({"role":"user","content":"Reply with OK."})],
                &Value::Null,
                credential,
                false,
            )
            .await?;
            Ok(())
        })
        .await
        .context("Model connection test timed out")?
    }

    async fn complete_with_credential(
        &self,
        project: &str,
        model: Option<&str>,
        messages: &[Value],
        parameters: &Value,
        credential: Option<&str>,
        reject_truncated: bool,
    ) -> Result<(String, Value)> {
        let (route, body) = self.completion_request(model, messages, parameters)?;
        let value = bounded_json(
            self.send_request_with_credential(project, route, &body, credential, || Ok(()))
                .await?,
        )
        .await?;
        self.completion_result(value, reject_truncated)
    }

    /// The host selects the model and owns its credentials. Re-check the project's
    /// authorization after any Keychain prompt, immediately before submitting data.
    pub(crate) async fn plugin_completion(
        &self,
        project: &str,
        prompt: &str,
        usage: &mut Value,
        before_send: impl FnOnce() -> Result<()> + Send,
    ) -> Result<String> {
        let (route, body) = self.completion_request(
            None,
            &[json!({"role":"user","content":prompt})],
            &json!({"max_tokens":2048}),
        )?;
        // Each plugin execution may submit only one prompt, even on transport errors.
        let request = client_builder()
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(20))
            .build()?
            .post(self.endpoint(route)?)
            .json(&body);
        let request = self.with_key(project, request).await?;
        before_send()?;
        let response = request.send().await?;
        if !response.status().is_success() {
            bail!("{} returned HTTP {}", self.name, response.status().as_u16());
        }
        let response = bounded_json(response).await?;
        // The provider can bill for a truncated or empty answer.
        *usage = metrics(&response["usage"]);
        self.completion_text(&response, true)
    }

    // The native DeepSeek endpoint accepts max_completion_tokens but ignores
    // it. Keep the same bound for generated requests and proxied chat calls.
    pub(crate) fn normalize_chat_limit(&self, body: &mut Value) {
        let model = body["model"].as_str().unwrap_or(&self.model);
        if (self.base.host_str() == Some("api.deepseek.com") || model.starts_with("deepseek-"))
            && body["max_tokens"].is_null()
            && let Some(limit) = body
                .as_object_mut()
                .and_then(|body| body.remove("max_completion_tokens"))
        {
            body["max_tokens"] = limit;
        }
    }

    fn completion_request(
        &self,
        model: Option<&str>,
        messages: &[Value],
        parameters: &Value,
    ) -> Result<(&'static str, Value)> {
        let model = model.filter(|s| !s.is_empty()).unwrap_or(&self.model);
        let mut body = json!({"model":model,"messages":messages});
        for field in ["temperature", "top_p"] {
            if parameters[field].is_number() {
                body[field] = parameters[field].clone();
            }
        }
        let max_tokens = output_limit(parameters)?;
        let route = if self.format == "anthropic" {
            let (system, chat): (Vec<_>, Vec<_>) = messages
                .iter()
                .partition(|message| message["role"] == "system");
            let system = system
                .iter()
                .filter_map(|message| message["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            if !system.is_empty() {
                body["system"] = json!(system);
            }
            body["messages"] = json!(chat);
            body["max_tokens"] = json!(max_tokens.unwrap_or(2048));
            "messages"
        } else {
            if let Some(max_tokens) = max_tokens {
                body["max_completion_tokens"] = json!(max_tokens);
                self.normalize_chat_limit(&mut body);
            }
            "chat/completions"
        };
        Ok((route, body))
    }

    fn completion_result(&self, value: Value, reject_truncated: bool) -> Result<(String, Value)> {
        Ok((
            self.completion_text(&value, reject_truncated)?,
            metrics(&value["usage"]),
        ))
    }

    fn completion_text(&self, value: &Value, reject_truncated: bool) -> Result<String> {
        if reject_truncated
            && (value["stop_reason"] == "max_tokens"
                || value["choices"][0]["finish_reason"] == "length")
        {
            return Err(TruncatedCompletion.into());
        }
        let output = if self.format == "anthropic" {
            value["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            value["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        if output.trim().is_empty() {
            bail!("{} returned no text", self.name);
        }
        Ok(output)
    }

    pub(crate) fn is_embedding_model(model: &str) -> bool {
        model.to_ascii_lowercase().contains("embedding")
    }

    pub(crate) async fn test_embedding(
        &self,
        project: &str,
        model: &str,
        credential: Option<&str>,
    ) -> Result<()> {
        let response = self
            .send_request_with_credential(
                project,
                "embeddings",
                &json!({"model":model,"input":"test"}),
                credential,
                || Ok(()),
            )
            .await?;
        Self::embedding_vector(&bounded_json(response).await?)?;
        Ok(())
    }

    pub async fn embed(&self, project: &str, text: &str, dimensions: usize) -> Result<Vec<f64>> {
        if self.format != "openai" || self.embedding_model.is_empty() {
            bail!("Choose a configured embeddings model");
        }
        let value = self
            .send(
                project,
                "embeddings",
                &json!({"model":self.embedding_model,"input":text,"dimensions":dimensions}),
            )
            .await?;
        let vector = Self::embedding_vector(&value)?;
        if vector.len() != dimensions {
            bail!(
                "Embedding model returned {} dimensions, expected {dimensions}",
                vector.len()
            );
        }
        Ok(vector)
    }

    fn embedding_vector(value: &Value) -> Result<Vec<f64>> {
        let raw = value["data"][0]["embedding"]
            .as_array()
            .filter(|values| !values.is_empty())
            .context("Embedding response has no vector")?;
        let vector = raw
            .iter()
            .map(|v| {
                v.as_f64()
                    .filter(|f| f.is_finite())
                    .context("Invalid embedding component")
            })
            .collect::<Result<Vec<_>>>()?;
        if vector.iter().all(|value| *value == 0.) {
            bail!("Embedding model returned a zero vector");
        }
        Ok(vector)
    }
}

fn client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
}

fn client() -> Result<Client> {
    static CLIENT: std::sync::LazyLock<Result<Client, reqwest::Error>> =
        std::sync::LazyLock::new(|| client_builder().timeout(Duration::from_secs(120)).build());
    CLIENT
        .as_ref()
        .cloned()
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

pub(crate) async fn bounded_json(mut response: reqwest::Response) -> Result<Value> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if data.len() + chunk.len() > RESPONSE_CAP {
            bail!("Model response is too large");
        }
        data.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&data)?)
}

pub(crate) fn metrics(data: &Value) -> Value {
    let mut result = Map::new();
    for (name, keys) in [
        ("input", &["prompt_tokens", "input_tokens"][..]),
        ("output", &["completion_tokens", "output_tokens"][..]),
        ("total", &["total_tokens"][..]),
        ("input_cached", &["cache_read_input_tokens"][..]),
        ("input_cache_write", &["cache_creation_input_tokens"][..]),
    ] {
        if let Some(number) = keys
            .iter()
            .find_map(|name| data[*name].as_i64())
            .filter(|n| *n >= 0)
        {
            result.insert(name.to_owned(), json!(number));
        }
    }
    // Report total input consistently. Anthropic excludes cache reads/writes
    // from input_tokens. Chat Completions and Responses already include hits.
    if let Some(input) = result.get("input").and_then(Value::as_i64) {
        if data.get("cache_read_input_tokens").is_some()
            || data.get("cache_creation_input_tokens").is_some()
        {
            let total = ["input_cached", "input_cache_write"]
                .iter()
                .fold(input, |n, key| {
                    n.saturating_add(result.get(*key).and_then(Value::as_i64).unwrap_or_default())
                });
            result.insert("input".into(), json!(total));
        } else if let Some(hits) = [
            &data["prompt_cache_hit_tokens"],
            &data["prompt_tokens_details"]["cached_tokens"],
            &data["input_tokens_details"]["cached_tokens"],
        ]
        .into_iter()
        .filter_map(Value::as_i64)
        .find(|hits| (0..=input).contains(hits))
        {
            result.insert("input_cached".into(), json!(hits));
        }
    }
    Value::Object(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn output_limit_follows_the_selected_model_and_rejects_invalid_limits() -> Result<()> {
        let provider = Provider::from_value(&json!({
            "id":"fixture", "name":"local","model":"chat","format":"openai",
            "baseUrl":"http://127.0.0.1:1/v1"
        }))?;
        let parameters = json!({"max_tokens":6});
        let (_, chat) = provider.completion_request(None, &[], &parameters)?;
        assert_eq!(chat["max_completion_tokens"], 6);
        let (_, flash) = provider.completion_request(Some("deepseek-flash"), &[], &parameters)?;
        assert_eq!(flash["max_tokens"], 6);
        assert!(flash.get("max_completion_tokens").is_none());
        for n in [json!(0), json!(-1), json!(2.5)] {
            assert!(
                provider
                    .completion_request(None, &[], &json!({"max_tokens":n}))
                    .is_err()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn connection_test_uses_the_selected_model_and_temporary_credential() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = Router::new()
            .route(
                "/v1/embeddings",
                post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                    assert_eq!(headers["authorization"], "Bearer fixture");
                    assert_eq!(body, json!({"model":"Mixed-Embedding","input":"test"}));
                    Json(json!({"data":[{"embedding":[1]}]}))
                }),
            )
            .route(
                "/v1/chat/completions",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["model"], "chat");
                    assert!(body["messages"].is_array());
                    Json(json!({"choices":[{"message":{"content":"OK"}}]}))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for model in ["Mixed-Embedding", "chat"] {
            let provider = Provider::from_value(&json!({
                "id":"fixture","name":"local","model":model,"format":"openai",
                "baseUrl":format!("http://{address}/v1"),
            }))?;
            provider.test_connection("project", Some("fixture")).await?;
        }
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn plugin_calls_recheck_authorization_and_use_only_the_approved_model() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let app = Router::new()
            .route("/v1/chat/completions", post(move |Json(data):Json<Value>| async move {
                seen.fetch_add(1,Ordering::Relaxed);
                assert_eq!(data, json!({"model":"pinned","messages":[{"role":"user","content":"prompt"}],"max_completion_tokens":2048}));
                Json(json!({"choices":[{"message":{"content":"answer"}}],
                            "usage":{"prompt_tokens":3,"completion_tokens":7,"total_tokens":10}}))
            }))
            .route("/v1/messages", post(|Json(data):Json<Value>| async move {
                assert_eq!(data["model"], "pinned");
                assert_eq!(data["max_tokens"],2048);
                (StatusCode::TEMPORARY_REDIRECT,[("location","/v1/chat/completions")])
            }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let configured = |format| {
            Provider::from_value(&json!({
                "id":"fixture","name":"local","model":"pinned","format":format,
                "baseUrl":format!("http://{address}/v1"),
            }))
        };
        let provider = configured("openai")?;
        let mut usage = Value::Null;
        let blocked = provider
            .plugin_completion("project", "private", &mut usage, || bail!("grant revoked"))
            .await;
        assert_eq!(blocked.unwrap_err().to_string(), "grant revoked");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let text = provider
            .plugin_completion("project", "prompt", &mut usage, || Ok(()))
            .await?;
        assert_eq!(text, "answer");
        assert_eq!(usage, json!({"input":3,"output":7,"total":10}));
        let error = configured("anthropic")?
            .plugin_completion("project", "prompt", &mut usage, || Ok(()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("HTTP 307"));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        server.abort();
        Ok(())
    }
}
