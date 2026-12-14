//! Application-wide immutable packages with project-local activation and grants.
//! The workspace resource API cannot write to these tables.
mod host;
mod manifest;
#[cfg(test)]
mod tests;

use crate::{
    providers::{ORGANIZATION_CONNECTIONS, Provider},
    shared::required,
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::{Context, Result, bail, ensure};
pub(crate) use host::run;
pub use host::worker;
pub use manifest::cli;
use manifest::{Evaluator, Mode, Package};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use uuid::Uuid;

pub(crate) const SCHEMA: &str = include_str!("store.sql");

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binding {
    id: String,
    version: String,
    digest: String,
    evaluator_id: String,
}

struct Grant {
    connection: String,
    model: String,
    fingerprint: String,
    generation: String,
}

impl Grant {
    fn provider(&self, db: &Connection, project: &str) -> Result<Provider> {
        Provider::effective(db, project, &self.connection)?
            .filter(|p| p.model == self.model && p.completion_fingerprint() == self.fingerprint)
            .context("The approved connection changed. Authorize the plugin again.")
    }
}

// Recheck the effective provider inside the connection write transaction. A
// project override can hide an inherited connection with a *different* ID.
// Removing a stale grant makes that loss permanent even if the user undoes
// the change before an in-flight execution checks its generation again.
pub(crate) fn revoke_stale_grants(
    tx: &rusqlite::Transaction<'_>,
    project: &str,
    kind: &str,
) -> Result<()> {
    let scope = match kind {
        "llm-connections" => Some(project),
        ORGANIZATION_CONNECTIONS if project == DEFAULT_PROJECT => None,
        _ => return Ok(()),
    };
    reconcile_grants(tx, scope)
}

pub(crate) fn reconcile_grants(tx: &rusqlite::Transaction<'_>, scope: Option<&str>) -> Result<()> {
    let connections = tx
        .prepare(
            "SELECT DISTINCT project, connection FROM plugin_grants
             WHERE ?1 IS NULL OR project=?1",
        )?
        .query_map([scope], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut revoke = tx.prepare_cached(
        "DELETE FROM plugin_grants
         WHERE project=?1 AND connection=?2 AND fingerprint IS NOT ?3",
    )?;
    for (project, connection) in connections {
        let current = Provider::effective(tx, &project, &connection)?
            .map(|provider| provider.completion_fingerprint());
        revoke.execute(params![project, connection, current])?;
    }
    Ok(())
}

fn grant(db: &Connection, project: &str, sha: &str, item: &str) -> Result<Option<Grant>> {
    Ok(db
        .query_row(
            "SELECT connection, model, fingerprint, generation FROM plugin_grants
         WHERE project=?1 AND digest=?2 AND evaluator=?3",
            params![project, sha, item],
            |row| {
                Ok(Grant {
                    connection: row.get(0)?,
                    model: row.get(1)?,
                    fingerprint: row.get(2)?,
                    generation: row.get(3)?,
                })
            },
        )
        .optional()?)
}

fn generation(db: &Connection, project: &str, sha: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT generation FROM plugin_enablements WHERE project=?1 AND digest=?2",
            params![project, sha],
            |r| r.get(0),
        )
        .optional()?)
}

fn descriptor(db: &Connection, project: &str, sha: &str, package: Package) -> Result<Value> {
    let m = package.manifest;
    let mut evaluators = vec![];
    for item in m.contributes.evaluators {
        let mut row = serde_json::to_value(&item)?;
        row["authorization"] = match grant(db, project, sha, &item.id)? {
            Some(g) => json!({
                "connectionId": g.connection,
                "model": g.model,
                "generation": g.generation,
                "valid": g.provider(db, project).is_ok()
            }),
            None => Value::Null,
        };
        evaluators.push(row);
    }
    Ok(json!({
        "id": m.id, "name": m.name, "version": m.version, "description": m.description,
        "publisher": m.publisher, "apiVersion": m.api_version, "digest": sha,
        "enabled": generation(db, project, sha)?.is_some(), "evaluators": evaluators
    }))
}

fn verify(bytes: &[u8], id: &str, version: &str, sha: &str) -> Result<Package> {
    ensure!(digest(bytes) == sha, "Installed plugin package has changed");
    let pkg = manifest::parse(bytes)?;
    ensure!(
        pkg.manifest.id == id && pkg.manifest.version == version,
        "Plugin identity mismatch"
    );
    Ok(pkg)
}

fn package(db: &Connection, id: &str, version: &str, sha: &str) -> Result<Package> {
    let bytes: Vec<u8> = db
        .query_row(
            "SELECT package FROM plugin_packages WHERE id=?1 AND version=?2 AND digest=?3",
            params![id, version, sha],
            |row| row.get(0),
        )
        .optional()?
        .context("Install the exact plugin version to continue")?;
    verify(&bytes, id, version, sha)
}

fn list(store: &Store, project: &str) -> Result<Value> {
    let connections = store
        .effective_providers(project)?
        .iter()
        .filter_map(|v| Provider::from_value(v).ok())
        .map(|p| {
            json!({
                "id": p.id, "name": p.name, "model": p.model,
                "fingerprint": p.completion_fingerprint()
            })
        })
        .collect::<Vec<_>>();
    store.access(|db| {
        let mut q = db.prepare(
            "SELECT id, version, digest, package FROM plugin_packages ORDER BY id,version",
        )?;
        let mut rows = q.query([])?;
        let mut packages = vec![];
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            let version = row.get_ref(1)?.as_str()?;
            let sha = row.get_ref(2)?.as_str()?;
            // A corrupted or incompatible package must remain removable, and
            // must never prevent the user from managing other packages.
            let bytes = row.get_ref(3)?.as_blob().unwrap_or_default();
            packages.push(match verify(bytes, id, version, sha) {
                Ok(pkg) => descriptor(db, project, sha, pkg)?,
                Err(_) => json!({
                    "id": id, "name": id, "version": version, "digest": sha,
                    "unavailable": true, "enabled": generation(db, project, sha)?.is_some(),
                    "evaluators": []
                }),
            });
        }
        Ok(json!({"packages": packages, "connections": connections}))
    })
}

fn install(store: &Store, project: &str, path: &Path) -> Result<Value> {
    ensure!(
        path.is_absolute() && path.extension().is_some_and(|s| s == "confuse-plugin"),
        "Choose a .confuse-plugin file"
    );
    let bytes = manifest::read(path)?;
    let pkg = manifest::parse(&bytes)?;
    let sha = digest(&bytes);
    store.transaction(|tx| {
        let changed = tx.execute(
            "INSERT OR IGNORE INTO plugin_packages(id,version,digest,package) VALUES(?1,?2,?3,?4)",
            params![pkg.manifest.id, pkg.manifest.version, sha, bytes],
        )?;
        ensure!(changed == 1, "This plugin version is already installed");
        descriptor(tx, project, &sha, pkg)
    })
}

fn authorize(db: &Connection, project: &str, sha: &str, pkg: Package, data: &Value) -> Result<()> {
    let item = required(data, "evaluatorId")?;
    ensure!(
        generation(db, project, sha)?.is_some(),
        "Enable this plugin first"
    );
    ensure!(
        pkg.manifest
            .contributes
            .evaluators
            .iter()
            .any(|v| v.id == item && v.mode == Mode::Model),
        "This evaluator does not declare model access"
    );
    let provider = Provider::effective(db, project, required(data, "connectionId")?)?
        .context("Connection is unavailable")?;
    let fingerprint = provider.completion_fingerprint();
    ensure!(
        fingerprint == required(data, "fingerprint")?,
        "Connection changed. Review the current model before authorizing."
    );
    db.execute(
        "INSERT OR REPLACE INTO plugin_grants(project,digest,evaluator,connection,model,fingerprint,generation)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![project, sha, item, provider.id, provider.model, fingerprint, Uuid::new_v4().to_string()],
    )?;
    Ok(())
}

fn change(db: &Connection, project: &str, channel: &str, data: &Value) -> Result<()> {
    let id = required(data, "id")?;
    let version = required(data, "version")?;
    let sha = required(data, "digest")?;
    let installed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM plugin_packages WHERE id=?1 AND version=?2 AND digest=?3)",
        params![id, version, sha],
        |row| row.get(0),
    )?;
    ensure!(installed, "Install the exact plugin version to continue");
    match channel {
        "plugins.enable" => {
            package(db, id, version, sha)?;
            db.execute(
                "INSERT OR IGNORE INTO plugin_enablements(project,digest,generation) VALUES(?1,?2,?3)",
                params![project, sha, Uuid::new_v4().to_string()],
            )?;
        }
        "plugins.disable" => {
            db.execute(
                "DELETE FROM plugin_enablements WHERE project=?1 AND digest=?2",
                params![project, sha],
            )?;
        }
        "plugins.uninstall" => {
            let changed = db.execute(
                "DELETE FROM plugin_packages WHERE digest=?1 AND NOT EXISTS(
                    SELECT 1 FROM plugin_enablements WHERE digest=?1 AND project<>?2
                 )",
                params![sha, project],
            )?;
            ensure!(
                changed == 1,
                "Disable this plugin version in the other projects first"
            );
        }
        "plugins.authorize" => authorize(db, project, sha, package(db, id, version, sha)?, data)?,
        "plugins.revoke" => {
            db.execute(
                "DELETE FROM plugin_grants WHERE project=?1 AND digest=?2 AND evaluator=?3",
                params![project, sha, required(data, "evaluatorId")?],
            )?;
        }
        _ => bail!("Unknown plugin operation"),
    }
    Ok(())
}

pub(crate) fn handle(store: &Store, channel: &str, data: &Value) -> Result<Value> {
    let project = required(data, "project")?;
    ensure!(store.has_project(project)?, "Project not found");
    match channel {
        "plugins.list" => list(store, project),
        "plugins.install" => install(store, project, Path::new(required(data, "path")?)),
        _ => {
            store.transaction(|tx| change(tx, project, channel, data))?;
            store.plugins_changed().notify_waiters();
            Ok(json!(true))
        }
    }
}

struct Resolved {
    binding: Binding,
    item: Evaluator,
    script: String,
    config: Value,
    enabled: String,
    grant: Option<String>,
    provider: Option<Provider>,
}

impl Resolved {
    fn epoch(&self) -> String {
        format!("{}:{}", self.enabled, self.grant.as_deref().unwrap_or(""))
    }

    fn current(&self, db: &Connection, project: &str) -> Result<()> {
        ensure!(
            generation(db, project, &self.binding.digest)?.as_ref() == Some(&self.enabled),
            "Plugin was disabled during execution"
        );
        if let Some(token) = &self.grant {
            let g = grant(db, project, &self.binding.digest, &self.item.id)?
                .filter(|g| &g.generation == token)
                .context("Plugin model permission changed")?;
            g.provider(db, project)?;
        }
        Ok(())
    }
}

fn resolve(db: &Connection, project: &str, definition: &Value) -> Result<Resolved> {
    let binding: Binding =
        serde_json::from_value(definition["plugin"].clone()).context("Invalid plugin reference")?;
    let mut pkg = package(db, &binding.id, &binding.version, &binding.digest)?;
    let enabled =
        generation(db, project, &binding.digest)?.context("Enable this plugin in this project")?;
    let item = pkg
        .manifest
        .contributes
        .evaluators
        .into_iter()
        .find(|c| c.id == binding.evaluator_id)
        .context("Unknown evaluator contribution")?;
    let script = pkg
        .scripts
        .remove(&item.id)
        .context("Missing evaluator script")?;
    let config = item.configure(&definition["config"])?;
    let (provider, grant) = if item.mode == Mode::Model {
        let g = grant(db, project, &binding.digest, &item.id)?
            .context("Authorize a project model for this evaluator")?;
        (Some(g.provider(db, project)?), Some(g.generation))
    } else {
        (None, None)
    };
    Ok(Resolved {
        binding,
        item,
        script,
        config,
        enabled,
        grant,
        provider,
    })
}

pub(crate) fn normalize(store: &Store, project: &str, definition: &Value) -> Result<Value> {
    let resolved = store.access(|db| resolve(db, project, definition))?;
    Ok(json!({
        "type": "PLUGIN",
        "plugin": resolved.binding,
        "config": resolved.config,
        "usesModel": resolved.provider.is_some(),
        "model": resolved.provider.map(|p| p.model),
        "vars": [], "variableMapping": null, "sourceCode": null, "sourceCodeLanguage": null,
        "prompt": null, "promptMessages": null, "modelParams": null, "provider": null,
        "outputDefinition": null
    }))
}

// Drafts derive their model from the active grant. Saved definitions must
// still agree with that grant at activation and again when results commit.
fn resolve_saved(db: &Connection, project: &str, definition: &Value) -> Result<Resolved> {
    let resolved = resolve(db, project, definition)?;
    ensure!(
        definition["model"] == json!(resolved.provider.as_ref().map(|p| &p.model)),
        "The authorized model changed. Save a new evaluator version."
    );
    ensure!(
        definition["usesModel"] == resolved.provider.is_some(),
        "Inconsistent evaluator capability"
    );
    Ok(resolved)
}

pub(crate) fn check(db: &Connection, project: &str, definition: &Value) -> Result<()> {
    resolve_saved(db, project, definition).map(|_| ())
}

pub(crate) fn blocked(store: &Store, project: &str, definition: &Value) -> Option<String> {
    store
        .access(|db| check(db, project, definition))
        .err()
        .map(|e| e.to_string())
}

pub(crate) fn epoch(db: &Connection, project: &str, definition: &Value) -> Result<String> {
    Ok(resolve_saved(db, project, definition)?.epoch())
}

pub(crate) fn grant_generation(
    db: &Connection,
    project: &str,
    definition: &Value,
) -> Result<Option<String>> {
    Ok(resolve_saved(db, project, definition)?.grant)
}
