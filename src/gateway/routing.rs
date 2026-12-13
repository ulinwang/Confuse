//! Resolve gateway connections and model grants independently of the HTTP adapter.
use super::connections;
use crate::{
    providers::{GATEWAY_CONNECTIONS, Provider},
    store::{DEFAULT_PROJECT, GatewayKey, Store},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) struct Catalog<'a> {
    key: &'a GatewayKey,
    project: Vec<Value>,
    workspace: Vec<Value>,
}

pub(super) struct Selection {
    pub provider: Provider,
    pub credentials_project: String,
    pub model: Option<String>,
    pub provider_name: Value,
}

#[derive(Debug)]
pub(super) enum RouteError {
    Invalid(&'static str),
    Forbidden(&'static str),
    Config(anyhow::Error),
}

impl<'a> Catalog<'a> {
    pub fn load(store: &Store, key: &'a GatewayKey) -> anyhow::Result<Self> {
        Ok(Self {
            key,
            project: store.resources(&key.project, "llm-connections")?,
            workspace: if key.workspace_connections {
                store.resources(DEFAULT_PROJECT, GATEWAY_CONNECTIONS)?
            } else {
                Vec::new()
            },
        })
    }

    fn providers(&self, format: &str) -> Vec<(&Value, &str, bool)> {
        self.workspace
            .iter()
            .filter(|row| row["status"] == "ENABLED")
            .map(|row| (row, DEFAULT_PROJECT, true))
            .chain(
                self.project
                    .iter()
                    .map(|row| (row, self.key.project.as_str(), false)),
            )
            .filter(|(row, _, _)| row["format"] == format)
            .collect()
    }

    pub fn models(&self, format: &str) -> Option<BTreeSet<String>> {
        if self.key.allowed_models.is_none() && self.workspace.is_empty() {
            return None;
        }
        Some(
            self.providers(format)
                .iter()
                .flat_map(|(provider, _, workspace)| {
                    let name = provider["name"].as_str().unwrap_or_default();
                    connection_models(provider, *workspace)
                        .into_iter()
                        .filter(|model| connections::model_enabled(provider, model))
                        .map(move |model| format!("{name}:{model}"))
                })
                .filter(|slug| model_allowed(self.key.allowed_models.as_deref(), slug))
                .collect(),
        )
    }

    pub fn select(&self, format: &str, payload: &mut Value) -> Result<Selection, RouteError> {
        let providers = self.providers(format);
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
                self.workspace
                    .iter()
                    .any(|item| connection_named(item, name))
            })
        {
            return Err(RouteError::Forbidden(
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
            .ok_or(RouteError::Invalid(
                "Select a model and an enabled gateway connection",
            ))?;
        if *workspace
            && model
                .as_deref()
                .is_some_and(|model| !connections::model_enabled(row, model))
        {
            return Err(RouteError::Forbidden(
                "Model is disabled for this gateway connection",
            ));
        }
        let provider = Provider::from_value(row).map_err(RouteError::Config)?;
        if let Some(patterns) = self.key.allowed_models.as_deref() {
            let Some(model) = model.as_deref() else {
                return Err(RouteError::Invalid("Select a model for this gateway key"));
            };
            if !model_allowed(Some(patterns), &format!("{}:{model}", provider.name)) {
                return Err(RouteError::Forbidden(
                    "Model is not allowed for this gateway key",
                ));
            }
        }
        if explicit.is_some()
            && let Some(model) = &model
        {
            payload["model"] = json!(model);
        }
        Ok(Selection {
            provider,
            credentials_project: (*credentials_project).to_owned(),
            model,
            provider_name: row["provider"].clone(),
        })
    }
}

fn connection_named(row: &Value, name: &str) -> bool {
    row["name"]
        .as_str()
        .is_some_and(|current| current.eq_ignore_ascii_case(name))
}

fn connection_models(row: &Value, workspace: bool) -> std::collections::BTreeSet<String> {
    if workspace {
        return connections::models(row);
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
