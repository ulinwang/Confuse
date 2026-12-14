//! Configured model endpoints. Inference never depends on workspace or gateway transports.
pub(crate) mod connections;
mod credentials;
mod inference;
pub(crate) mod pricing;
mod telemetry;

pub(crate) use inference::{TruncatedCompletion, bounded_json, metrics};
pub use telemetry::{Completion, record_completion};
pub(crate) use telemetry::{capture_chat_tools, prepare_completion, reject_completion};

use crate::{
    model::stable_id,
    shared::required,
    store::{DEFAULT_PROJECT, Store, decode},
};
use anyhow::{Context, Result, bail};
use reqwest::Url;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::net::IpAddr;

pub(crate) const GATEWAY_CONNECTIONS: &str = "gateway-connections";
pub(crate) const ORGANIZATION_CONNECTIONS: &str = "organization-llm-connections";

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
        let base = validate_endpoint(required(data, "baseUrl")?)?;
        let format = required(data, "format")?;
        if !matches!(format, "openai" | "anthropic") {
            bail!("Choose an OpenAI-compatible or Anthropic endpoint");
        }
        Ok(Self {
            id: required(data, "id")?.to_owned(),
            name: required(data, "name")?.to_owned(),
            format: format.to_owned(),
            base,
            model: required(data, "model")?.to_owned(),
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
