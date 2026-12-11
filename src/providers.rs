use crate::{
    api::{Failure, read_body},
    langfuse::{
        gateway::{Recording, recording},
        gateway_budgets, model_pricing,
    },
    model::{Observation, Record, Trace, now_ns, stable_id},
    resources::{read_resource, read_resources},
    store::{DEFAULT_PROJECT, Store, decode},
};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use reqwest::{Client, Url};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use security_framework::{base::Result as KeychainResult, passwords};
use serde_json::{Map, Value, json};
use std::{net::IpAddr, time::Duration};
use uuid::Uuid;

const SERVICE: &str = "io.github.ulinwang.confuse";
const PREVIOUS_SERVICE: &str = "io.github.ulinwang.confuse-zero";
const KEYCHAIN_ITEM_NOT_FOUND: i32 = -25300;
const KEY_BINDING_PREFIX: &str = "\0confuse:model-key:1\0";
const VERSIONED_KEY: &str = "slot-";
const RESPONSE_CAP: usize = 1_048_576;
pub(crate) const GATEWAY_CONNECTIONS: &str = "gateway-connections";
pub(crate) const ORGANIZATION_CONNECTIONS: &str = "organization-llm-connections";

#[derive(Debug)]
pub(crate) struct TruncatedCompletion;

impl std::fmt::Display for TruncatedCompletion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Model output was truncated")
    }
}

impl std::error::Error for TruncatedCompletion {}

#[derive(Clone, Debug)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub format: String,
    base: Url,
    pub model: String,
    pub embedding_model: String,
    has_key: bool,
    organization_owned: bool,
    credential_version: Option<String>,
}

impl Provider {
    pub fn from_value(data: &Value) -> Result<Self> {
        let base = validate_endpoint(field(data, "baseUrl")?)?;
        let format = field(data, "format")?;
        if !matches!(format, "openai" | "anthropic") {
            bail!("Choose an OpenAI-compatible or Anthropic endpoint");
        }
        Ok(Self {
            id: field(data, "id")?.to_owned(),
            name: field(data, "name")?.to_owned(),
            format: format.to_owned(),
            base,
            model: field(data, "model")?.to_owned(),
            embedding_model: data["embeddingModel"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            has_key: data["hasKey"].as_bool().unwrap_or_default(),
            organization_owned: data["scope"] == "organization",
            credential_version: data["credentialVersion"].as_str().map(str::to_owned),
        })
    }

    pub(crate) fn effective(conn: &Connection, project: &str, id: &str) -> Result<Option<Self>> {
        Ok(effective_connections(conn, project, Some(id))?
            .iter()
            .find_map(|row| Self::from_value(row).ok()))
    }

    pub fn endpoint(&self, relative: &str) -> Result<Url> {
        Ok(self.base.join(relative.trim_start_matches('/'))?)
    }

    pub(crate) async fn harbor_config(
        &self,
        project: &str,
        agent: &str,
    ) -> Result<(Value, Option<String>)> {
        let format = match (agent, self.format.as_str()) {
            ("terminus-2", "openai") => "openai_chat_completions",
            ("terminus-2" | "claude-code", "anthropic") => "anthropic_messages",
            ("codex", "openai") => "openai_responses",
            _ => bail!("The chosen agent requires a compatible model connection"),
        };
        if agent != "terminus-2" && (self.base.scheme() != "https" || !self.has_key) {
            bail!("Sandboxed agents require an HTTPS connection and an API key");
        }
        let secret = self.key(project).await?;
        Ok((
            json!({"id":self.id,"name":self.model,"base":self.base.as_str().trim_end_matches('/'),
            "format":format,"hasKey":self.has_key,"scope":if self.organization_owned {"organization"} else {"project"}}),
            secret,
        ))
    }

    pub(crate) fn completion_fingerprint(&self) -> String {
        stable_id(
            &[
                &self.id,
                &self.format,
                self.base.as_str(),
                &self.model,
                self.credential_version.as_deref().unwrap_or_default(),
                if self.organization_owned {
                    "organization"
                } else {
                    "project"
                },
                if self.has_key {
                    "authenticated"
                } else {
                    "keyless"
                },
            ],
            32,
        )
    }

    fn credential_binding(&self) -> Option<String> {
        self.credential_version
            .as_deref()
            .map(|version| stable_id(&[version, &self.format, self.base.as_str()], 32))
    }

    async fn with_key(
        &self,
        project: &str,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder> {
        let key = self.key(project).await?;
        Ok(self.authenticate(builder, key.as_deref()))
    }

    async fn key(&self, project: &str) -> Result<Option<String>> {
        if self.has_key {
            let owner = if self.organization_owned {
                DEFAULT_PROJECT
            } else {
                project
            };
            Ok(Some(
                model_key(
                    key_account(owner, &self.id, self.credential_version.as_deref()),
                    self.credential_binding(),
                )
                .await?,
            ))
        } else {
            Ok(None)
        }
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
        self.send_request_with_credential(project, route, value, None)
            .await
    }

    async fn send_request_with_credential(
        &self,
        project: &str,
        route: &str,
        value: &Value,
        credential: Option<&str>,
    ) -> Result<reqwest::Response> {
        let request = client()?.post(self.endpoint(route)?).json(value);
        let request = match credential {
            Some(key) => self
                .authenticate(request, Some(key))
                .timeout(Duration::from_secs(20)),
            None => self.with_key(project, request).await?,
        };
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
        self.complete_with_credential(project, model, messages, parameters, None, false)
            .await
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
        let messages = [json!({"role":"user","content":"How are you?"})];
        tokio::time::timeout(
            Duration::from_secs(22),
            self.complete_with_credential(
                project,
                None,
                &messages,
                &Value::Null,
                credential,
                false,
            ),
        )
        .await
        .context("Model connection test timed out")??;
        Ok(())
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
        let model = model.filter(|s| !s.is_empty()).unwrap_or(&self.model);
        let mut body = json!({"model":model,"messages":messages});
        for field in ["temperature", "top_p"] {
            if parameters[field].is_number() {
                body[field] = parameters[field].clone();
            }
        }
        let max_tokens = parameters["max_tokens"].as_u64().filter(|n| *n > 0);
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
            }
            "chat/completions"
        };
        let value = bounded_json(
            self.send_request_with_credential(project, route, &body, credential)
                .await?,
        )
        .await?;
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
        Ok((output, metrics(&value["usage"])))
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
        let raw = value["data"][0]["embedding"]
            .as_array()
            .context("Embedding response has no vector")?;
        let vector = raw
            .iter()
            .map(|v| {
                v.as_f64()
                    .filter(|f| f.is_finite())
                    .context("Invalid embedding component")
            })
            .collect::<Result<Vec<_>>>()?;
        if vector.len() != dimensions || vector.iter().all(|value| *value == 0.) {
            bail!(
                "Embedding model returned {} dimensions, expected {dimensions}",
                vector.len()
            );
        }
        Ok(vector)
    }
}

impl Store {
    pub fn provider(&self, project: &str, id: &str) -> Result<Provider> {
        let item = self.resource(project, "llm-connections", id)?;
        let item = match item {
            Some(item) => item,
            None => self
                .resource(DEFAULT_PROJECT, ORGANIZATION_CONNECTIONS, id)?
                .context("Model connection is unavailable")?,
        };
        Provider::from_value(&item)
    }

    pub(crate) fn effective_providers(&self, project: &str) -> Result<Vec<Value>> {
        self.access(|conn| effective_connections(conn, project, None))
    }

    pub fn configure_provider(&self, project: &str, data: Value) -> Result<Value> {
        self.configure_provider_for(project, "llm-connections", data)
    }

    pub(crate) fn configure_provider_for(
        &self,
        project: &str,
        kind: &str,
        data: Value,
    ) -> Result<Value> {
        self.configure_provider_with(project, kind, data, write_model_key, delete_model_key)
    }

    fn configure_provider_with(
        &self,
        project: &str,
        kind: &str,
        mut data: Value,
        write_credential: impl Fn(&str, &str, &[u8]) -> Result<()>,
        delete_credential: impl Fn(&str) -> Result<()>,
    ) -> Result<Value> {
        let id = data["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let secret = data
            .as_object_mut()
            .context("Invalid connection")?
            .remove("apiKey");
        let key = secret
            .as_ref()
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        data["id"] = json!(id);
        data["scope"] = json!(if kind == ORGANIZATION_CONNECTIONS {
            "organization"
        } else {
            "project"
        });
        let previous = self
            .resource(project, kind, &id)?
            .filter(|row| row["id"] == id);
        let old = previous.as_ref().map(Provider::from_value).transpose()?;
        data["hasKey"] = json!(key.is_some() || old.as_ref().is_some_and(|old| old.has_key));
        data["credentialVersion"] = match key {
            Some(_) => json!(format!("{VERSIONED_KEY}{}", Uuid::new_v4())),
            None => json!(
                old.as_ref()
                    .and_then(|old| old.credential_version.as_deref())
            ),
        };
        let provider = Provider::from_value(&data)?;
        if key.is_none()
            && old.as_ref().is_some_and(|old| {
                old.has_key && (old.base != provider.base || old.format != provider.format)
            })
        {
            bail!("Re-enter the credential before changing the model endpoint");
        }
        let retired = previous
            .as_ref()
            .map(|row| stored_key_account(project, row))
            .transpose()?
            .flatten();
        let staged = key.map(|_| {
            key_account(
                project,
                &provider.id,
                provider.credential_version.as_deref(),
            )
        });
        let ready = if let Some((account, key)) = staged.as_deref().zip(key) {
            let binding = provider
                .credential_binding()
                .context("Credential binding is missing")?;
            self.access(|conn| track_unused_key(conn, account))?;
            // Keychain can wait for authorization. The configured version still points to its old slot.
            write_credential(SERVICE, account, encode_model_key(&binding, key).as_bytes())
        } else {
            Ok(())
        };
        let result = ready.and_then(|()| {
            self.access(|conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let current = read_resource(&tx, project, kind, &id)?.filter(|row| row["id"] == id);
                ensure!(
                    current == previous,
                    "Connection changed while saving. Try again."
                );
                let saved = Self::write_resource(&tx, project, kind, data)?;
                if let Some(account) = &staged {
                    tx.execute(
                        "DELETE FROM model_credential_cleanup WHERE account=?1",
                        [account],
                    )?;
                    if let Some(account) = &retired {
                        track_unused_key(&tx, account)?;
                    }
                }
                tx.commit()?;
                Ok(saved)
            })
        });
        if result.is_ok() {
            self.recap_changed().notify_waiters();
        }
        if let Some(account) = &staged {
            let unused = if result.is_ok() {
                retired.as_deref()
            } else {
                Some(account.as_str())
            };
            if let Some(unused) = unused
                && self.discard_model_key(unused, &delete_credential).is_err()
            {
                eprintln!("Unused model credential remains queued for cleanup");
            }
        }
        result
    }

    pub fn remove_provider(&self, project: &str, id: &str) -> Result<bool> {
        self.remove_provider_for(project, "llm-connections", id)
    }

    pub(crate) fn remove_provider_for(&self, project: &str, kind: &str, id: &str) -> Result<bool> {
        let Some(connection) = self.resource(project, kind, id)? else {
            return Ok(false);
        };
        let id = field(&connection, "id")?;
        let account = stored_key_account(project, &connection)?;
        self.transaction(|tx| {
            ensure!(
                read_resource(tx, project, kind, id)?.as_ref() == Some(&connection),
                "Connection changed while removing it. Try again."
            );
            tx.execute(
                "DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
                params![project, kind, id],
            )?;
            if let Some(account) = &account {
                track_unused_key(tx, account)?;
            }
            Ok(())
        })?;
        self.recap_changed().notify_waiters();
        if let Some(account) = account {
            self.discard_retired_provider_keys(&[account]);
        }
        Ok(true)
    }

    pub fn remove_provider_keys(&self) -> Result<()> {
        for project in self.projects()? {
            for kind in [
                "llm-connections",
                ORGANIZATION_CONNECTIONS,
                GATEWAY_CONNECTIONS,
            ] {
                for item in self.resources(&project.id, kind)? {
                    if let Some(account) = stored_key_account(&project.id, &item)? {
                        delete_model_key(&account)?;
                    }
                }
            }
        }
        let unused = self.access(|conn| {
            let mut query = conn.prepare("SELECT account FROM model_credential_cleanup")?;
            Ok(query
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for account in unused {
            self.discard_model_key(&account, delete_model_key)?;
        }
        Ok(())
    }

    pub(crate) fn retire_project_provider_keys(
        tx: &Transaction<'_>,
        project: &str,
    ) -> Result<Vec<String>> {
        let mut accounts = Vec::new();
        for item in read_resources(tx, project, "llm-connections")? {
            if let Some(account) = stored_key_account(project, &item)? {
                track_unused_key(tx, &account)?;
                accounts.push(account);
            }
        }
        Ok(accounts)
    }

    pub(crate) fn discard_retired_provider_keys(&self, accounts: &[String]) {
        for account in accounts {
            if self.discard_model_key(account, delete_model_key).is_err() {
                eprintln!("Unused model credential remains queued for cleanup");
            }
        }
    }

    fn discard_model_key(&self, account: &str, delete: impl Fn(&str) -> Result<()>) -> Result<()> {
        delete(account)?;
        self.access(|conn| {
            conn.execute(
                "DELETE FROM model_credential_cleanup WHERE account=?1",
                [account],
            )?;
            Ok(())
        })
    }
}

fn effective_connections(conn: &Connection, project: &str, id: Option<&str>) -> Result<Vec<Value>> {
    let mut query = conn.prepare_cached(
        "SELECT r.data FROM resources r WHERE (?4 IS NULL OR r.id=?4)
         AND ((r.project=?1 AND r.kind='llm-connections')
           OR (r.project=?2 AND r.kind=?3 AND NOT EXISTS(
               SELECT 1 FROM resources p
               WHERE p.project=?1 AND p.kind='llm-connections' AND p.name=r.name)))
         ORDER BY r.kind='llm-connections' DESC,r.created_ns DESC,r.id",
    )?;
    query
        .query_map(
            params![project, DEFAULT_PROJECT, ORGANIZATION_CONNECTIONS, id],
            |row| row.get::<_, String>(0),
        )?
        .map(|row| decode(&row?))
        .collect()
}

fn track_unused_key(conn: &Connection, account: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO model_credential_cleanup(account) VALUES(?1)",
        [account],
    )?;
    Ok(())
}

fn write_model_key(service: &str, account: &str, key: &[u8]) -> Result<()> {
    passwords::set_generic_password(service, account, key)
        .context("Could not store model API key in Keychain")
}

fn delete_model_key(account: &str) -> Result<()> {
    let result =
        with_keychain_service(|service| passwords::delete_generic_password(service, account));
    check_key_removed(result.map(|_| ()))
}

fn check_key_removed(result: KeychainResult<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.code() == KEYCHAIN_ITEM_NOT_FOUND => Ok(()),
        Err(error) => Err(error).context("Could not remove model API key from Keychain"),
    }
}

// Existing connections keep the Keychain service that owns their credentials.
fn with_keychain_service<T>(
    mut operation: impl FnMut(&str) -> KeychainResult<T>,
) -> KeychainResult<(&'static str, T)> {
    match operation(SERVICE) {
        Err(error) if error.code() == KEYCHAIN_ITEM_NOT_FOUND => {
            operation(PREVIOUS_SERVICE).map(|value| (PREVIOUS_SERVICE, value))
        }
        result => result.map(|value| (SERVICE, value)),
    }
}

fn read_model_key(account: &str) -> KeychainResult<(&'static str, Vec<u8>)> {
    with_keychain_service(|service| passwords::get_generic_password(service, account))
}

fn stored_key_account(project: &str, row: &Value) -> Result<Option<String>> {
    if row["hasKey"] != true {
        return Ok(None);
    }
    Ok(Some(key_account(
        project,
        field(row, "id")?,
        row["credentialVersion"].as_str(),
    )))
}

fn key_account(project: &str, id: &str, version: Option<&str>) -> String {
    if let Some(slot) = version.and_then(|value| value.strip_prefix(VERSIONED_KEY)) {
        format!("model-slot:{project}:{id}:{slot}")
    } else {
        format!("{project}:{id}")
    }
}

fn encode_model_key(binding: &str, key: &str) -> String {
    format!("{KEY_BINDING_PREFIX}{binding}\0{key}")
}

fn decode_model_key(raw: Vec<u8>, binding: Option<&str>) -> Result<String> {
    let raw = String::from_utf8(raw).context("Invalid model API key")?;
    if let Some(stored) = raw.strip_prefix(KEY_BINDING_PREFIX) {
        let (version, key) = stored.split_once('\0').context("Invalid model API key")?;
        ensure!(Some(version) == binding, "The model credential changed");
        return Ok(key.to_owned());
    }
    ensure!(binding.is_none(), "The model credential changed");
    Ok(raw)
}

async fn model_key(account: String, binding: Option<String>) -> Result<String> {
    static CREDENTIAL_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    tokio::time::timeout(Duration::from_secs(12), async {
        let permit = CREDENTIAL_READS.acquire().await?;
        let (_, data) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            read_model_key(&account).context("Model API key could not be read from Keychain")
        })
        .await??;
        decode_model_key(data, binding.as_deref())
    })
    .await
    .context("Allow Confuse to read the model credential in Keychain and retry")?
}

fn validate_endpoint(value: &str) -> Result<Url> {
    let mut url = Url::parse(value).context("Enter a model endpoint URL")?;
    let host = url.host_str().context("Model endpoint requires a host")?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("Use an HTTPS endpoint or an HTTP loopback endpoint");
    }
    if !url.path().ends_with('/') {
        let p = format!("{}/", url.path());
        url.set_path(&p);
    }
    Ok(url)
}

fn field<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("{key} is required"))
}

fn client() -> Result<Client> {
    static CLIENT: std::sync::LazyLock<Result<Client, reqwest::Error>> =
        std::sync::LazyLock::new(|| {
            Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(Duration::from_secs(120))
                .connect_timeout(Duration::from_secs(10))
                .build()
        });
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

pub fn record_completion(store: &Store, project: &str, record: Completion) -> Result<String> {
    let id = stable_id(&[&Uuid::new_v4().to_string()], 16);
    let span = stable_id(&[&id, "completion"], 8);
    let end = now_ns();
    let trace = Trace {
        id: id.clone(),
        name: record.name.clone(),
        source: record.source.to_owned(),
        environment: record.environment.unwrap_or("default").to_owned(),
        input: record.input.clone(),
        output: record.output.clone(),
        metadata: record.metadata.clone(),
        start_ns: record.start,
        end_ns: end,
        received_ns: end,
        ..Default::default()
    };
    let mut obs = Observation {
        id: span,
        trace_id: id.clone(),
        kind: if let Some(kind) = record.observation_kind {
            kind
        } else if record.name == "embeddings" {
            "EMBEDDING"
        } else {
            "GENERATION"
        }
        .to_owned(),
        name: record.name,
        model: record.model,
        level: if record.error.is_some() {
            "ERROR"
        } else {
            "DEFAULT"
        }
        .to_owned(),
        status_message: record.error,
        environment: trace.environment.clone(),
        input: record.input,
        output: record.output,
        metadata: record.metadata,
        model_parameters: record.model_parameters,
        usage: record.usage,
        prompt_name: record.prompt_name,
        prompt_version: record.prompt_version,
        start_ns: record.start,
        end_ns: end,
        ..Default::default()
    };
    model_pricing::apply(store, project, &mut obs)?;
    store.ingest(
        project,
        &[Record {
            trace,
            observation: Some(obs),
            root: true,
        }],
    )?;
    Ok(id)
}

#[derive(Default)]
pub struct Completion {
    pub source: &'static str,
    pub environment: Option<&'static str>,
    pub observation_kind: Option<&'static str>,
    pub name: String,
    pub model: Option<String>,
    pub input: Value,
    pub output: Value,
    pub usage: Value,
    pub metadata: Value,
    pub model_parameters: Value,
    pub error: Option<String>,
    pub start: i64,
    pub prompt_name: Option<String>,
    pub prompt_version: Option<i64>,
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
    let project = key.project;
    let project_providers = store.resources(&project, "llm-connections")?;
    let workspace_providers = if key.workspace_connections {
        store.resources(DEFAULT_PROJECT, GATEWAY_CONNECTIONS)?
    } else {
        Vec::new()
    };
    let providers = workspace_providers
        .iter()
        .filter(|row| row["status"] == "ENABLED")
        .map(|row| (row, DEFAULT_PROJECT, true))
        .chain(
            project_providers
                .iter()
                .map(|row| (row, project.as_str(), false)),
        )
        .filter(|(row, _, _)| row["format"] == format)
        .collect::<Vec<_>>();
    if route == "models" && (key.allowed_models.is_some() || !workspace_providers.is_empty()) {
        let models: std::collections::BTreeSet<_> = providers
            .iter()
            .flat_map(|(provider, _, workspace)| {
                let name = provider["name"].as_str().unwrap_or_default();
                connection_models(provider, *workspace)
                    .into_iter()
                    .filter(|model| {
                        crate::langfuse::gateway_connections::model_enabled(provider, model)
                    })
                    .map(move |model| format!("{name}:{model}"))
            })
            .filter(|slug| model_allowed(key.allowed_models.as_deref(), slug))
            .collect();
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
    let requested = payload["model"].as_str();
    let explicit_model = requested.and_then(|model| model.split_once(':'));
    let explicit = explicit_model.and_then(|(name, model)| {
        providers
            .iter()
            .find(|(item, _, _)| connection_named(item, name))
            .map(|provider| (provider, model))
    });
    if explicit.is_none()
        && explicit_model.is_some_and(|(name, _)| {
            workspace_providers
                .iter()
                .any(|item| connection_named(item, name))
        })
    {
        return Err(Failure::forbidden(
            "This gateway connection is unavailable for the request",
        ));
    }
    let model = explicit
        .map(|(_, model)| model)
        .or(requested)
        .map(str::to_owned);
    let (row, credentials_project, workspace) = explicit
        .map(|(selected, _)| selected)
        .or_else(|| {
            providers.iter().find(|(item, _, workspace)| {
                model
                    .as_ref()
                    .is_some_and(|model| connection_models(item, *workspace).contains(model))
            })
        })
        .or_else(|| providers.iter().find(|(_, _, workspace)| !workspace))
        .or_else(|| providers.first().filter(|_| model.is_none()))
        .ok_or_else(|| Failure::bad("Select a model and an enabled gateway connection"))?;
    if *workspace
        && model
            .as_deref()
            .is_some_and(|model| !crate::langfuse::gateway_connections::model_enabled(row, model))
    {
        return Err(Failure::forbidden(
            "Model is disabled for this gateway connection",
        ));
    }
    let provider = Provider::from_value(row)?;
    if let Some(patterns) = key.allowed_models.as_deref() {
        let Some(model) = model.as_deref() else {
            return Err(Failure::bad("Select a model for this gateway key"));
        };
        if !model_allowed(Some(patterns), &format!("{}:{model}", provider.name)) {
            return Err(Failure::forbidden(
                "Model is not allowed for this gateway key",
            ));
        }
    }
    if explicit.is_some()
        && let Some(model) = &model
    {
        payload["model"] = json!(model);
    }
    let url = provider.endpoint(route)?;
    let mut request = client()?.request(method.clone(), url);
    if method == Method::POST {
        if route == "chat/completions" && payload["stream"] == true {
            if !payload["stream_options"].is_object() {
                payload["stream_options"] = json!({});
            }
            payload["stream_options"]["include_usage"] = json!(true);
        }
        request = request.json(&payload);
    }
    let start = now_ns();
    if key.workspace_connections
        && route != "models"
        && gateway_budgets::exceeded(store, &key.id, key.service_account)?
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
        "gatewayConnectionName":provider.name,"gatewayProvider":row["provider"],"gatewayFormat":format});
    let model_parameters = if let Some(tier) = payload["service_tier"].as_str() {
        json!({"service_tier":tier})
    } else {
        Value::Null
    };
    let reply = match provider
        .with_key(credentials_project, request)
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
                let _ = gateway_budgets::notify(&store,&project_id,&key.id,key.service_account);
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

fn connection_named(row: &Value, name: &str) -> bool {
    row["name"]
        .as_str()
        .is_some_and(|current| current.eq_ignore_ascii_case(name))
}

fn connection_models(row: &Value, workspace: bool) -> std::collections::BTreeSet<String> {
    if workspace {
        return crate::langfuse::gateway_connections::models(row);
    }
    crate::resources::string_list(&row["customModels"])
        .into_iter()
        .chain(
            ["model", "embeddingModel"]
                .into_iter()
                .filter_map(|key| row[key].as_str())
                .filter(|model| !model.is_empty())
                .map(str::to_owned),
        )
        .collect()
}

// Match the pinned gateway's case-insensitive connection:model glob contract.
fn model_allowed(patterns: Option<&[String]>, slug: &str) -> bool {
    let Some(patterns) = patterns else {
        return true;
    };
    let slug = slug.to_lowercase();
    let mut include_pattern = false;
    let mut included = false;
    for pattern in patterns {
        let pattern = pattern.to_lowercase();
        if let Some(exclude) = pattern.strip_prefix('-') {
            if glob(exclude, &slug) {
                return false;
            }
        } else {
            include_pattern = true;
            included |= glob(&pattern, &slug);
        }
    }
    !include_pattern || included
}

fn glob(pattern: &str, value: &str) -> bool {
    let parts: Vec<_> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == value;
    }
    let Some(mut body) = value
        .strip_prefix(parts[0])
        .and_then(|value| value.strip_suffix(parts[parts.len() - 1]))
    else {
        return false;
    };
    for part in &parts[1..parts.len() - 1] {
        let Some((_, rest)) = body.split_once(part) else {
            return false;
        };
        body = rest;
    }
    true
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

pub(crate) fn metrics(data: &Value) -> Value {
    let mut result = Map::new();
    for (name, keys) in [
        ("input", &["prompt_tokens", "input_tokens"][..]),
        ("output", &["completion_tokens", "output_tokens"][..]),
        ("total", &["total_tokens"][..]),
        ("input_cached", &["cache_read_input_tokens"][..]),
        ("input_cache_write", &["cache_creation_input_tokens"][..]),
    ] {
        if let Some(number) = keys.iter().find_map(|name| data[*name].as_i64()) {
            result.insert(name.to_owned(), json!(number));
        }
    }
    Value::Object(result)
}

#[cfg(test)]
mod keychain_tests {
    use super::*;
    use security_framework::base::Error;

    #[test]
    fn waiting_for_keychain_leaves_storage_free_and_rejects_a_stale_edit() -> Result<()> {
        use std::{sync::mpsc, thread};

        let temp = tempfile::tempdir()?;
        let path = temp.path().join("confuse.sqlite");
        let store = Store::open(&path)?;
        let other = Store::open(path)?;
        let config = |model, key| {
            json!({
                "id":"test","name":"Fixture","format":"openai","model":model,
                "baseUrl":"https://fixture.example/v1","apiKey":key,
            })
        };
        store.configure_provider(DEFAULT_PROJECT, config("initial", None))?;
        let (in_keychain, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (write_finished, written) = mpsc::channel();
        let (discard, discarded) = mpsc::channel();

        thread::scope(|scope| -> Result<()> {
            let edit_store = store.clone();
            let edit = scope.spawn(move || {
                edit_store.configure_provider_with(
                    DEFAULT_PROJECT,
                    "llm-connections",
                    config("stale", Some("fixture key")),
                    |_, account, _| {
                        in_keychain.send(account.to_owned())?;
                        wait.recv_timeout(Duration::from_secs(8))?;
                        Ok(())
                    },
                    |account| {
                        discard.send(account.to_owned())?;
                        Ok(())
                    },
                )
            });
            let staged = started.recv_timeout(Duration::from_secs(5))?;
            scope.spawn(|| {
                let result = (|| -> Result<()> {
                    store.ingest(
                        DEFAULT_PROJECT,
                        &[Record {
                            trace: Trace {
                                id: "sdk-while-saving".to_owned(),
                                source: "SDK".to_owned(),
                                ..Default::default()
                            },
                            observation: None,
                            root: true,
                        }],
                    )?;
                    other.configure_provider(DEFAULT_PROJECT, config("newer", None))?;
                    Ok(())
                })();
                write_finished.send(result).unwrap();
            });

            let progress = written.recv_timeout(Duration::from_secs(1));
            release.send(())?;
            let rejected = edit.join().unwrap();
            progress
                .context("Storage could not write while the credential operation was waiting")??;
            assert!(
                rejected
                    .unwrap_err()
                    .to_string()
                    .contains("Connection changed")
            );
            assert_eq!(discarded.try_recv()?, staged);
            let saved = store
                .resource(DEFAULT_PROJECT, "llm-connections", "test")?
                .unwrap();
            assert_eq!(saved["model"], "newer");
            assert_eq!(saved["hasKey"], false);
            Ok(())
        })
    }

    #[test]
    fn credential_rotation_commits_a_new_slot_before_removing_the_previous_key() -> Result<()> {
        use std::cell::RefCell;

        let store = Store::memory()?;
        let slots = RefCell::new(std::collections::BTreeMap::new());
        let config = |base, key| {
            store.configure_provider_with(
                DEFAULT_PROJECT,
                "llm-connections",
                json!({"id":"fixture","name":"Fixture","format":"openai","model":"model","baseUrl":base,"apiKey":key}),
                |_, account, credential| {
                    slots.borrow_mut().insert(account.to_owned(), credential.to_vec());
                    Ok(())
                },
                |account| {
                    assert!(slots.borrow_mut().remove(account).is_some());
                    Ok(())
                },
            )
        };
        let first = config("https://first.example/v1", "first fixture key")?;
        let first_slot = stored_key_account(DEFAULT_PROJECT, &first)?.unwrap();
        let second = config("https://second.example/v1", "second fixture key")?;
        let second_slot = stored_key_account(DEFAULT_PROJECT, &second)?.unwrap();
        let slots = slots.borrow();
        assert_ne!(first_slot, second_slot);
        assert!(!slots.contains_key(&first_slot));
        let encoded = slots.get(&second_slot).unwrap();
        let updated = Provider::from_value(&second)?;
        assert_eq!(
            decode_model_key(encoded.clone(), updated.credential_binding().as_deref())?,
            "second fixture key"
        );
        assert_eq!(
            store.resource(DEFAULT_PROJECT, "llm-connections", "fixture")?,
            Some(second)
        );
        let cleanup: i64 = store.access(|conn| {
            Ok(
                conn.query_row("SELECT count(*) FROM model_credential_cleanup", [], |row| {
                    row.get(0)
                })?,
            )
        })?;
        assert_eq!(cleanup, 0);
        Ok(())
    }

    #[test]
    fn a_saved_credential_only_matches_its_endpoint_and_version() -> Result<()> {
        let row = |base, version| {
            Provider::from_value(&json!({
                "id": "fixture", "name": "Fixture", "model": "model", "format": "openai",
                "baseUrl": base, "hasKey": true, "credentialVersion": version,
            }))
        };
        let original = row("https://original.example/v1", Some("first"))?;
        let updated = row("https://updated.example/v1", Some("second"))?;
        let wrong_endpoint = row("https://original.example/v1", Some("second"))?;
        let wrong_version = row("https://updated.example/v1", Some("first"))?;
        let binding = updated.credential_binding().unwrap();
        let stored = encode_model_key(&binding, "synthetic credential");

        for provider in [original, wrong_endpoint, wrong_version] {
            assert!(
                decode_model_key(
                    stored.as_bytes().to_vec(),
                    provider.credential_binding().as_deref()
                )
                .is_err()
            );
        }
        assert!(decode_model_key(stored.as_bytes().to_vec(), None).is_err());
        assert!(decode_model_key(b"legacy credential".to_vec(), Some(&binding)).is_err());
        assert_eq!(
            decode_model_key(b"legacy credential".to_vec(), None)?,
            "legacy credential"
        );
        assert_eq!(
            decode_model_key(stored.into_bytes(), Some(&binding))?,
            "synthetic credential"
        );
        Ok(())
    }

    #[test]
    fn stored_keys_use_the_service_that_owns_them() -> KeychainResult<()> {
        let current = with_keychain_service(|service| {
            assert_eq!(service, SERVICE);
            Ok("current key")
        })?;
        assert_eq!(current, (SERVICE, "current key"));

        let mut attempts = Vec::new();
        let previous = with_keychain_service(|service| {
            attempts.push(service.to_owned());
            if service == SERVICE {
                return Err(Error::from_code(KEYCHAIN_ITEM_NOT_FOUND));
            }
            Ok("previous key")
        })?;
        assert_eq!(attempts, [SERVICE, PREVIOUS_SERVICE]);
        assert_eq!(previous, (PREVIOUS_SERVICE, "previous key"));
        Ok(())
    }

    #[test]
    fn a_keychain_access_error_does_not_try_the_previous_service() {
        let access_error = -25308;
        let error = with_keychain_service::<()>(|service| {
            assert_eq!(service, SERVICE);
            Err(Error::from_code(access_error))
        })
        .unwrap_err();
        assert_eq!(error.code(), access_error);
    }
}
