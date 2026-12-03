mod profiles;
mod results;
#[cfg(test)]
mod tests;

use crate::{
    model::{iso, now_ns, stable_id},
    store::Store,
};
use anyhow::{Context, Result, bail};
use profiles::{Profile, Secrets, is_domestic};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::ErrorKind,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, Command},
    sync::watch,
    time::{Instant, timeout_at},
};
use uuid::Uuid;

const MAX_ACTIVE: usize = 4;
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(35);
const LAUNCH_EXPIRED: &str = "Harbor start timed out before the run was accepted. Try again.";
const TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);
const STOP_GRACE: Duration = Duration::from_secs(22);
const CLEANUP_CONCURRENCY: u64 = 8;
const CLEANUP_ATTEMPT_SECONDS: u64 = 30;
const AGENTS: &[&str] = &["oracle", "terminus-2", "codex", "claude-code"];
const STATES: &[&str] = &[
    "queued",
    "running",
    "canceling",
    "completed",
    "failed",
    "canceled",
    "interrupted",
];
pub(crate) const SCHEMA: &str = include_str!("store.sql");

#[derive(Clone)]
pub(crate) struct Harbor {
    state: Arc<State>,
}

struct State {
    store: Store,
    directory: PathBuf,
    runtime: PathBuf,
    home: PathBuf,
    stopping: AtomicBool,
    active: Mutex<HashMap<(String, String), Active>>,
}

struct Active {
    signal: watch::Sender<Option<Stop>>,
    keys: Secrets,
}

#[derive(Clone, Copy)]
enum Stop {
    Cancel,
    Interrupt,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    agent: String,
    provider: String,
    attempts: usize,
    concurrency: usize,
    model: Option<Value>,
    profile: Option<Profile>,
    task_count: usize,
    source: String,
    revision: Option<String>,
    parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_fingerprint: Option<String>,
}

fn key_fingerprint(id: &str, keys: &Secrets) -> String {
    let mut parts = vec!["harbor-result-redaction-v1", id];
    for (name, key) in keys {
        parts.extend([name.as_str(), key.as_str()]);
    }
    stable_id(&parts, 32)
}

struct Run {
    id: String,
    name: String,
    status: String,
    spec: Spec,
    created_at: String,
    updated_at: String,
    error: Option<String>,
    cleanup_pending: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SandboxCleanupReport {
    credentials_verified: bool,
    failed: usize,
    unconfirmed_absent: usize,
}

impl Run {
    fn public(&self) -> Value {
        json!({
            "id":self.id,"name":self.name,"status":self.status,
            "agent":self.spec.agent,"provider":self.spec.provider,"model":self.spec.model.as_ref().map(|model| &model["name"]),
            "attempts":self.spec.attempts,"concurrency":self.spec.concurrency,"taskCount":self.spec.task_count,
            "source":self.spec.source,"revision":self.spec.revision,"parent":self.spec.parent,
            "createdAt":self.created_at,"updatedAt":self.updated_at,"error":self.error,"cleanupPending":self.cleanup_pending,
        })
    }
}

pub(super) fn now() -> String {
    iso(now_ns())
}

fn field<'a>(data: &'a Value, name: &str, limit: usize) -> Result<&'a str> {
    let value = optional(data, name, limit)?;
    if value.is_empty() {
        bail!("Missing {name}")
    }
    Ok(value)
}

pub(super) fn optional<'a>(data: &'a Value, name: &str, limit: usize) -> Result<&'a str> {
    let Some(value) = data.get(name).filter(|value| !value.is_null()) else {
        return Ok("");
    };
    let value = value.as_str().context("Invalid Harbor text input")?.trim();
    if value.len() > limit || value.chars().any(char::is_control) {
        bail!("Invalid {name}")
    }
    Ok(value)
}

fn identifier(data: &Value, name: &str) -> Result<String> {
    let value = field(data, name, 36)?;
    let id = Uuid::parse_str(value).context("Invalid Harbor identifier")?;
    if id.to_string() != value {
        bail!("Invalid Harbor identifier")
    }
    Ok(value.into())
}

fn number(data: &Value, key: &str, min: usize, max: usize) -> Result<usize> {
    let value = data[key]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .context("Invalid run limit")?;
    if !(min..=max).contains(&value) {
        bail!("Invalid {key} limit")
    }
    Ok(value)
}

fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    Ok(())
}

fn remove_directory(path: &Path) -> Result<()> {
    if let Err(error) = fs::remove_dir_all(path) {
        match error.kind() {
            ErrorKind::NotFound => return Ok(()),
            ErrorKind::PermissionDenied => make_directories_writable(path)?,
            _ => return Err(error.into()),
        }
    } else {
        return Ok(());
    }
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

fn make_directories_writable(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    if info.is_dir() {
        let mode = info.permissions().mode();
        if mode & 0o700 != 0o700 {
            fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700))?;
        }
        for entry in fs::read_dir(path)? {
            make_directories_writable(&entry?.path())?;
        }
    }
    Ok(())
}

struct PendingSnapshot(PathBuf);

impl PendingSnapshot {
    fn new(parent: &Path, id: &str) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix(id)
            .rand_bytes(0)
            .tempdir_in(parent)?;
        Ok(Self(directory.keep()))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn keep(mut self) -> PathBuf {
        std::mem::take(&mut self.0)
    }
}

impl Drop for PendingSnapshot {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty()
            && let Err(error) = remove_directory(&self.0)
        {
            eprintln!("Harbor could not remove an unfinished snapshot: {error}");
        }
    }
}

fn try_file_lease(path: &Path) -> Result<Option<fs::File>> {
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == ErrorKind::WouldBlock {
        return Ok(None);
    }
    Err(error.into())
}

fn project_directory(root: &Path, project: &str) -> Result<PathBuf> {
    if project.is_empty()
        || project.len() > 160
        || !project
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        bail!("Invalid project identifier");
    }
    Ok(root.join(project))
}

impl Harbor {
    pub(crate) fn open(store: Store, data: PathBuf, home: PathBuf) -> Result<Self> {
        let runtime = env::var_os("CONFUSE_HARBOR_RUNTIME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("desktop/build/harbor-runtime"));
        let directory = data.join("Harbor");
        store.access(|conn| {
            conn.execute(
                "UPDATE harbor_runs SET status='interrupted',updated_at=?1,cleanup_pending=1
                 WHERE status IN ('queued','running','canceling')",
                [now()],
            )?;
            Ok(())
        })?;
        let harbor = Self {
            state: Arc::new(State {
                store,
                runtime,
                directory,
                home,
                stopping: AtomicBool::new(false),
                active: Mutex::new(HashMap::new()),
            }),
        };
        // Established runs own their snapshots. Wizard previews expire with the desktop session.
        let _ = harbor.discard_all_previews()?;
        Ok(harbor)
    }

    pub(crate) async fn handle(&self, channel: &str, data: &Value) -> Result<Value> {
        if self.state.stopping.load(Ordering::Relaxed) {
            bail!("Confuse is closing")
        }
        let project = field(data, "project", 160)?;
        self.require_project(project)?;
        match channel {
            "harbor.settings" => self.settings(project),
            "harbor.doctor" => self.query("doctor", &json!({}), &Secrets::new(), 19).await,
            "harbor.save-profile" | "harbor.test-profile" | "harbor.remove-profile" => {
                let provider = field(data, "provider", 20)?;
                if !profiles::CLOUDS.contains(&provider) {
                    bail!("Unknown sandbox provider")
                }
                match channel {
                    "harbor.save-profile" => self.save_profile(project, provider, data).await,
                    "harbor.test-profile" => self.test_profile(project, provider).await,
                    _ => self.remove_profile(project, provider).await,
                }
            }
            "harbor.prepare-source" => self.prepare_source(project, data, false).await,
            "harbor.prepare-local" => self.prepare_source(project, data, true).await,
            "harbor.preview" => self.preview(project, data).await,
            "harbor.discard-preview" => {
                let id = identifier(data, "id")?;
                let _guard = self.state.store.lock_harbor().await;
                self.require_project(project)?;
                remove_directory(&self.project_root(project)?.join("previews").join(id))?;
                Ok(json!(true))
            }
            "harbor.list" => self.list(project, data),
            "harbor.detail" => {
                let run = self.run(project, &identifier(data, "id")?)?;
                let mut detail = self.detail(project, &run)?;
                if let Some(scope) = self.cleanup_scope(project, &run) {
                    detail["cleanupScope"] = scope;
                }
                Ok(detail)
            }
            "harbor.artifact" => self.artifact(project, data),
            "harbor.cancel" => self.cancel(project, &identifier(data, "id")?),
            "harbor.retry-cleanup" => {
                self.retry_cleanup(
                    project,
                    &identifier(data, "id")?,
                    data.get("replacementCredentials"),
                )
                .await
            }
            "harbor.export" => {
                let run = self.run(project, &identifier(data, "id")?)?;
                if !self.run_root(project, &run.id)?.join("sealed").is_file() {
                    bail!("Exports are available once the run is sealed");
                }
                let keys = Secrets::new();
                let root = self.run_root(project, &run.id)?;
                let export = match data["format"].as_str() {
                    Some("json") => serde_json::to_string_pretty(&self.detail(project, &run)?)?,
                    Some("csv") => {
                        results::csv(&results::public_trials(&root, &keys, &run.status)?)
                    }
                    _ => bail!("Unknown Harbor export format"),
                };
                Ok(json!(export))
            }
            _ => bail!("Unsupported Harbor action"),
        }
    }

    fn require_project(&self, project: &str) -> Result<()> {
        if !self.state.store.has_project(project)? {
            bail!("Project not found");
        }
        Ok(())
    }

    fn project_root(&self, project: &str) -> Result<PathBuf> {
        project_directory(&self.state.directory, project)
    }

    fn run_root(&self, project: &str, id: &str) -> Result<PathBuf> {
        Ok(self.project_root(project)?.join("runs").join(id))
    }

    fn settings(&self, project: &str) -> Result<Value> {
        let models: Vec<_> = self.state.store.effective_providers(project)?.into_iter().map(|item|
            json!({"id":item["id"], "name":item["name"], "model":item["model"], "format":item["format"],
                "scope":item["scope"], "hasKey":item["hasKey"]})).collect();
        Ok(
            json!({"profiles":profiles::list(&self.state.store,project)?, "models":models,
            "runtime":self.state.runtime.join("python/bin/python3").is_file(), "version":"0.27.0"}),
        )
    }

    pub(super) fn ensure_profile_unused(&self, project: &str, provider: &str) -> Result<()> {
        let used = self.state.store.access(|conn| Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM harbor_runs WHERE project=?1 AND json_extract(spec,'$.provider')=?2
                AND (cleanup_pending=1 OR status IN ('queued','running','canceling')))",
            params![project,provider], |row| row.get::<_,bool>(0),
        )?))?;
        if used {
            bail!("Finish active runs and release their sandboxes before changing credentials")
        }
        Ok(())
    }

    async fn prepare_source(&self, project: &str, data: &Value, local: bool) -> Result<Value> {
        let id = Uuid::new_v4().to_string();
        let root = self.project_root(project)?.join("sources").join(&id);
        let mut arguments = if local {
            let path = data["path"]
                .as_str()
                .context("Choose a Harbor task folder")?;
            if path.len() > 4096 || path.contains('\0') || !Path::new(path).is_absolute() {
                bail!("Invalid Harbor task folder path");
            }
            json!({"kind":"local","path":path})
        } else {
            match data["kind"].as_str() {
                Some("smoke") => json!({"kind":"smoke"}),
                Some("registry") => json!({"kind":"registry","dataset":field(data,"dataset",160)?}),
                _ => bail!("Choose a Harbor task source"),
            }
        };
        {
            let _guard = self.state.store.lock_harbor().await;
            self.require_project(project)?;
            private_dir(&root)?;
        }
        arguments["root"] = json!(root);
        let result = self
            .query("prepare-source", &arguments, &Secrets::new(), 70)
            .await;
        match result {
            Ok(mut value) => {
                value["id"] = json!(id);
                Ok(value)
            }
            Err(error) => {
                let _ = fs::remove_dir_all(root);
                Err(error)
            }
        }
    }

    async fn preview(&self, project: &str, data: &Value) -> Result<Value> {
        let source = self
            .project_root(project)?
            .join("sources")
            .join(identifier(data, "sourceId")?);
        let tasks = data["tasks"]
            .as_array()
            .context("Select at least one task")?;
        let unique = tasks
            .iter()
            .filter_map(Value::as_str)
            .collect::<HashSet<_>>();
        if tasks.is_empty()
            || tasks.len() > 64
            || unique.len() != tasks.len()
            || unique.iter().any(|name| !results::valid_trial(name))
        {
            bail!("Select between 1 and 64 unique tasks");
        }
        let id = Uuid::new_v4().to_string();
        let (_lease, preview) = {
            let _guard = self.state.store.lock_harbor().await;
            self.require_project(project)?;
            let root = self.project_root(project)?;
            private_dir(&root)?;
            let lease = try_file_lease(&root.join(".preview.lock"))?
                .context("A Harbor snapshot is already being prepared for this project")?;
            let storage = root.join("previews");
            remove_directory(&storage)?;
            private_dir(&storage)?;
            let preview = PendingSnapshot::new(&storage, &id)?;
            (lease, preview)
        };
        let mut value = self
            .query(
                "materialize",
                &json!({"source":source,"preview":preview.path(),"tasks":tasks}),
                &Secrets::new(),
                285,
            )
            .await?;
        let _guard = self.state.store.lock_harbor().await;
        self.require_project(project)?;
        value["id"] = json!(id);
        value["bindings"] = json!(self.bound_providers(project, &value)?);
        let _ = preview.keep();
        Ok(value)
    }

    pub(crate) fn discard_all_previews(&self) -> Result<Option<tokio::task::JoinHandle<()>>> {
        let retired = self.state.directory.join(".retired-previews");
        for project in self.state.store.projects()? {
            let directory = self.project_root(&project.id)?.join("previews");
            if fs::symlink_metadata(&directory).is_ok() {
                // Detach stale previews before accepting requests. Deleting a large tree can take longer.
                if let Err(error) = self.retire_preview(&directory) {
                    eprintln!("Harbor could not retire a task preview: {error}");
                }
            }
        }
        Ok(retired.is_dir().then(|| {
            tokio::task::spawn_blocking(move || {
                for entry in fs::read_dir(retired).into_iter().flatten().flatten() {
                    if let Err(error) = remove_directory(&entry.path()) {
                        eprintln!("Harbor could not remove a task preview: {error}");
                    }
                }
            })
        }))
    }

    fn retire_preview(&self, source: &Path) -> Result<PathBuf> {
        let parent = self.state.directory.join(".retired-previews");
        private_dir(&parent)?;
        let retired = parent.join(Uuid::new_v4().to_string());
        fs::rename(source, &retired)?;
        Ok(retired)
    }

    fn bound_providers(&self, project: &str, manifest: &Value) -> Result<Vec<String>> {
        let tasks = manifest["tasks"]
            .as_array()
            .context("Invalid task snapshot")?;
        let mut providers = Vec::new();
        for provider in profiles::CLOUDS
            .iter()
            .filter(|provider| is_domestic(provider))
        {
            if let Some(profile) = profiles::lookup(&self.state.store, project, provider)?
                && self.binding_exists(project, &profile, tasks)?
            {
                providers.push((*provider).to_owned());
            }
        }
        Ok(providers)
    }

    fn binding_exists(&self, project: &str, profile: &Profile, tasks: &[Value]) -> Result<bool> {
        self.state.store.access(|conn| {
            let mut query = conn.prepare(
                "SELECT 1 FROM harbor_bindings WHERE project=?1 AND provider=?2
                AND generation=?3 AND fingerprint=?4",
            )?;
            for task in tasks {
                let hash = field(task, "fingerprint", 64)?;
                if !query.exists(params![project, profile.provider, profile.generation, hash])? {
                    return Ok(false);
                }
            }
            Ok(!tasks.is_empty())
        })
    }

    pub(crate) async fn launch(
        &self,
        data: &Value,
        rerun: bool,
        deadline_ms: Option<u64>,
    ) -> Result<Value> {
        let budget = deadline_ms
            .and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)))
            .map_or(LAUNCH_TIMEOUT, |deadline| {
                deadline
                    .duration_since(SystemTime::now())
                    .unwrap_or_default()
            })
            .min(LAUNCH_TIMEOUT);
        let deadline = Instant::now() + budget;
        let project = field(data, "project", 160)?;
        timeout_at(deadline, self.start(project, data, rerun, deadline))
            .await
            .context(LAUNCH_EXPIRED)?
    }

    async fn start(
        &self,
        project: &str,
        data: &Value,
        rerun: bool,
        deadline: Instant,
    ) -> Result<Value> {
        let _guard = self.state.store.lock_harbor().await;
        check_launch_deadline(deadline)?;
        if self.state.stopping.load(Ordering::Relaxed) {
            bail!("Confuse is closing");
        }
        self.require_project(project)?;
        let request = identifier(data, "requestId")?;
        if let Some(id) = self.state.store.access(|conn| {
            Ok(conn
                .query_row(
                    "SELECT id FROM harbor_runs WHERE project=?1 AND request=?2",
                    params![project, request],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })? {
            return Ok(json!({"id":id}));
        }
        if self.state.active.lock().unwrap().len() >= MAX_ACTIVE {
            bail!("Too many concurrent Harbor runs");
        }
        let (name, source_dir, mut spec) = if rerun {
            let prior = self.run(project, &identifier(data, "id")?)?;
            if matches!(prior.status.as_str(), "queued" | "running" | "canceling") {
                bail!("Wait for this run to finish before rerunning");
            }
            let source = self.run_root(project, &prior.id)?.join("snapshot");
            let mut spec = prior.spec;
            spec.parent = Some(prior.id);
            (prior.name, source, spec)
        } else {
            let preview = identifier(data, "previewId")?;
            let source = self.project_root(project)?.join("previews").join(preview);
            let spec = Spec {
                agent: field(data, "agent", 40)?.into(),
                provider: field(data, "provider", 40)?.into(),
                attempts: number(data, "attempts", 1, 5)?,
                concurrency: number(data, "concurrency", 1, 16)?,
                model: None,
                profile: None,
                task_count: 0,
                source: String::new(),
                revision: None,
                parent: None,
                key_fingerprint: None,
            };
            (field(data, "name", 180)?.to_owned(), source, spec)
        };
        if !AGENTS.contains(&spec.agent.as_str())
            || (spec.provider != "docker" && !profiles::CLOUDS.contains(&spec.provider.as_str()))
        {
            bail!("Choose an available Harbor agent and environment");
        }
        let manifest = results::raw_json(&source_dir, Path::new("manifest.json"))
            .context("Prepare a task snapshot first")?;
        let tasks = manifest["tasks"]
            .as_array()
            .filter(|tasks| !tasks.is_empty())
            .context("Invalid task snapshot")?;
        if tasks.len() * spec.attempts > 128 {
            bail!("A run can contain up to 128 trials")
        }
        if spec.concurrency > tasks.len() * spec.attempts {
            bail!("Concurrency exceeds the number of trials")
        }
        spec.task_count = tasks.len();
        spec.source = field(&manifest, "label", 180)?.into();
        spec.revision = manifest["revision"].as_str().map(str::to_owned);
        let mut keys = Secrets::new();
        let mut binding_needed = false;
        if spec.provider != "docker" {
            let profile = profiles::lookup(&self.state.store, project, &spec.provider)?
                .filter(|profile| profile.verified_at.is_some())
                .context("Verify sandbox credentials in Harbor settings first")?;
            if rerun
                && spec
                    .profile
                    .as_ref()
                    .is_none_or(|saved| saved.generation != profile.generation)
            {
                bail!(
                    "Sandbox credentials or template changed. Create a new run with the current configuration."
                );
            }
            if is_domestic(&spec.provider) {
                if tasks.iter().any(|item| item["domestic"] != true) {
                    bail!(
                        "This task requires an environment other than a domestic prebuilt template"
                    );
                }
                binding_needed = !self.binding_exists(project, &profile, tasks)?;
                if binding_needed && (rerun || data["bindTemplate"] != true) {
                    bail!("Confirm the template binding for the selected task environments");
                }
            }
            let owner = project.to_owned();
            let item = profile.clone();
            keys = tokio::task::spawn_blocking(move || profiles::get_keys(&owner, &item)).await??;
            spec.profile = Some(profile);
        }
        if spec.agent != "oracle" {
            let sandboxed = matches!(spec.agent.as_str(), "codex" | "claude-code");
            if sandboxed && data["allowModelKey"] != true {
                bail!("Confirm that the selected model key will be available inside the sandbox");
            }
            let model_id = if rerun {
                field(
                    spec.model
                        .as_ref()
                        .context("Missing saved model connection")?,
                    "id",
                    160,
                )?
            } else {
                field(data, "modelId", 160)?
            };
            let model = self.state.store.provider(project, model_id)?;
            let (current, secret) = model.harbor_config(project, &spec.agent).await?;
            if rerun && spec.model.as_ref() != Some(&current) {
                bail!(
                    "Model connection settings changed. Create a new run with the current configuration."
                );
            }
            if let Some(secret) = secret {
                keys.insert("CONFUSE_MODEL_KEY".to_owned(), secret);
            }
            spec.model = Some(current);
        }
        if self.state.stopping.load(Ordering::Relaxed) {
            bail!("Confuse is closing")
        }
        let id = Uuid::new_v4().to_string();
        spec.key_fingerprint = Some(key_fingerprint(&id, &keys));
        let runs = self.project_root(project)?.join("runs");
        private_dir(&runs)?;
        let staging = PendingSnapshot::new(&runs, &id)?;
        let origin = source_dir.clone();
        let staging = tokio::task::spawn_blocking(move || {
            copy_snapshot(&origin, &staging.path().join("snapshot"), deadline)?;
            Ok::<_, anyhow::Error>(staging)
        })
        .await??;
        let encoded = serde_json::to_string(&spec)?;
        fs::write(staging.path().join("spec.json"), &encoded)?;
        self.state.store.transaction(|tx| {
            check_launch_deadline(deadline)?;
            if self.state.stopping.load(Ordering::Relaxed) {
                bail!("Confuse is closing");
            }
            let now = now();
            tx.execute(
                "INSERT INTO harbor_runs(project,id,request,name,spec,status,created_at,updated_at)
                 VALUES(?1,?2,?3,?4,?5,'queued',?6,?6)",
                params![project,id,request,name,encoded,now],
            )?;
            if binding_needed && let Some(profile) = &spec.profile {
                for task in tasks {
                    tx.execute(
                        "INSERT OR IGNORE INTO harbor_bindings(project,provider,generation,fingerprint) VALUES(?1,?2,?3,?4)",
                        params![project,profile.provider,profile.generation,field(task,"fingerprint",64)?],
                    )?;
                }
            }
            check_launch_deadline(deadline)
        })?;
        let root = staging.keep();
        if !rerun {
            match self.retire_preview(&source_dir) {
                Ok(retired) => {
                    tokio::task::spawn_blocking(move || {
                        if let Err(error) = remove_directory(&retired) {
                            eprintln!("Harbor could not remove a consumed preview: {error}");
                        }
                    });
                }
                Err(_) => {
                    if let Err(error) = remove_directory(&source_dir) {
                        eprintln!("Harbor could not remove a consumed preview: {error}");
                    }
                }
            }
        }
        let (signal, stop) = watch::channel(None);
        self.state.active.lock().unwrap().insert(
            (project.to_owned(), id.clone()),
            Active {
                signal,
                keys: keys.clone(),
            },
        );
        let (worker, project, work_id) = (self.clone(), project.to_owned(), id.clone());
        tokio::spawn(async move { worker.execute(project, work_id, root, keys, stop).await });
        Ok(json!({"id":id}))
    }

    fn command(&self) -> Result<Command> {
        let python = self.state.runtime.join("python/bin/python3");
        if !python.is_file() {
            bail!("Harbor runtime is unavailable. Prepare the bundled runtime.")
        }
        let runner = self.state.runtime.join("runner.py");
        let home = self.state.directory.join("Runtime");
        private_dir(&home)?;
        let mut command = Command::new(python);
        command.args(["-I"]).arg(runner).env_clear().kill_on_drop(true).process_group(0)
            .env("HOME", &home).env("TMPDIR", env::temp_dir()).env("LANG", "en_US.UTF-8")
            .env("PATH", "/usr/local/bin:/opt/homebrew/bin:/Applications/Docker.app/Contents/Resources/bin:/usr/bin:/bin:/usr/sbin:/sbin")
            .env("GIT_CONFIG_NOSYSTEM","1").env("GIT_TERMINAL_PROMPT","0").env("GIT_ALLOW_PROTOCOL","https");
        let socket = self.state.home.join(".docker/run/docker.sock");
        if socket.exists() {
            command.env("DOCKER_HOST", format!("unix://{}", socket.display()));
        }
        let plugins = Path::new("/Applications/Docker.app/Contents/Resources/cli-plugins");
        let docker_config = home.join(".docker");
        private_dir(&docker_config)?;
        if plugins.is_dir() && !docker_config.join("config.json").is_file() {
            let config = json!({"cliPluginsExtraDirs":[plugins]});
            fs::write(
                docker_config.join("config.json"),
                serde_json::to_vec(&config)?,
            )?;
        }
        Ok(command)
    }

    pub(super) async fn query(
        &self,
        operation: &str,
        payload: &Value,
        keys: &Secrets,
        seconds: u64,
    ) -> Result<Value> {
        let mut process = self
            .command()?
            .arg(operation)
            .envs(keys)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Could not start Harbor")?;
        let pid = process.id();
        let mut input = process
            .stdin
            .take()
            .context("Could not open Harbor input")?;
        input.write_all(&serde_json::to_vec(payload)?).await?;
        drop(input);
        let output =
            match tokio::time::timeout(Duration::from_secs(seconds), process.wait_with_output())
                .await
            {
                Ok(output) => output?,
                Err(_) => {
                    signal_pid(pid, libc::SIGKILL, true);
                    bail!("Harbor request timed out")
                }
            };
        let result: Value = serde_json::from_slice(&output.stdout)
            .context("Harbor did not return a valid response")?;
        if let Some(message) = result["error"].as_str() {
            bail!("{}", results::redact(message, keys));
        }
        result
            .get("result")
            .cloned()
            .context("Harbor response is incomplete")
    }

    async fn execute(
        &self,
        project: String,
        id: String,
        root: PathBuf,
        keys: Secrets,
        stop: watch::Receiver<Option<Stop>>,
    ) {
        let outcome = self.run_process(&project, &id, &root, &keys, stop).await;
        let (status, error) = match outcome {
            Ok(status) => (
                status,
                (status == "failed").then_some(
                    "Harbor reported a failed trial. Open the logs for details.".to_owned(),
                ),
            ),
            Err(error) => ("failed", Some(results::redact(&error.to_string(), &keys))),
        };
        let release = self.release_sandboxes(&root, &keys, None).await.is_ok();
        let sealed = tokio::task::spawn_blocking(move || results::seal(&root, Some(&keys), status))
            .await
            .is_ok_and(|result| result.is_ok());
        let _guard = self.state.store.lock_harbor().await;
        let error = error.or_else(|| {
            (!sealed).then_some("Harbor could not prepare run results for export".to_owned())
        });
        let mut active = self.state.active.lock().unwrap();
        let _ = self.update(&project, &id, status, error.as_deref(), !release || !sealed);
        active.remove(&(project, id));
    }

    async fn release_sandboxes(
        &self,
        root: &Path,
        keys: &Secrets,
        replacement: Option<(&Profile, bool)>,
    ) -> Result<()> {
        let receipts = results::sandbox_receipts(root)?.len() as u64;
        if receipts == 0 {
            return Ok(());
        }
        let mut credentials = keys.clone();
        credentials.remove("CONFUSE_MODEL_KEY");
        let attempts = receipts.div_ceil(CLEANUP_CONCURRENCY) + u64::from(replacement.is_some());
        let output = self.query("cleanup", &json!({
            "root":root, "parallelism":CLEANUP_CONCURRENCY, "attemptSeconds":CLEANUP_ATTEMPT_SECONDS,
            "replacementProfile":replacement.map(|(profile, _)|profile),
            "confirmedAbsent":replacement.is_some_and(|(_, confirmed)|confirmed),
        }), &credentials, 12 + attempts * CLEANUP_ATTEMPT_SECONDS).await?;
        let report: SandboxCleanupReport = serde_json::from_value(output)
            .context("Harbor did not return a valid sandbox cleanup report")?;
        if !report.credentials_verified {
            bail!("The replacement sandbox credentials could not be verified");
        }
        if report.unconfirmed_absent > 0 {
            bail!(
                "Check the remaining sandboxes in the original provider console before confirming deletion"
            );
        }
        if report.failed > 0 {
            bail!("Some sandboxes could not be released. Retry sandbox cleanup.");
        }
        Ok(())
    }

    async fn run_process(
        &self,
        project: &str,
        id: &str,
        root: &Path,
        keys: &Secrets,
        mut stop: watch::Receiver<Option<Stop>>,
    ) -> Result<&'static str> {
        {
            let _active = self.state.active.lock().unwrap();
            if let Some(stop) = *stop.borrow() {
                return Ok(stop.status());
            }
            self.update(project, id, "running", None, true)?;
        }
        let output = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(root.join("runner.log"))?;
        let mut child = self
            .command()?
            .args(["run"])
            .arg(root)
            .current_dir(root)
            .envs(keys)
            .stdin(Stdio::piped())
            .stdout(output.try_clone()?)
            .stderr(output)
            .spawn()
            .context("Could not start the bundled Harbor runtime")?;
        let _parent_lease = child.stdin.take();
        tokio::select! {
            exit = child.wait() => Ok(if exit?.success() { "completed" } else { "failed" }),
            _ = stop.changed() => {
                let reason = (*stop.borrow()).unwrap_or(Stop::Interrupt);
                stop_child(&mut child).await;
                Ok(reason.status())
            }
            _ = tokio::time::sleep(TIMEOUT) => {
                stop_child(&mut child).await;
                bail!("The Harbor run exceeded its time limit")
            }
        }
    }

    fn update(
        &self,
        project: &str,
        id: &str,
        status: &str,
        error: Option<&str>,
        pending: bool,
    ) -> Result<()> {
        self.state.store.access(|conn| {
            conn.execute(
                "UPDATE harbor_runs SET status=?3,error=?4,updated_at=?5,cleanup_pending=?6
                WHERE project=?1 AND id=?2",
                params![project, id, status, error, now(), pending],
            )?;
            Ok(())
        })
    }

    fn cancel(&self, project: &str, id: &str) -> Result<Value> {
        let active = self.state.active.lock().unwrap();
        if let Some(run) = active.get(&(project.to_owned(), id.to_owned()))
            && !run.signal.is_closed()
        {
            let changed = self.state.store.access(|conn| {
                Ok(conn.execute(
                    "UPDATE harbor_runs SET status='canceling',error=NULL,updated_at=?3,cleanup_pending=1
                     WHERE project=?1 AND id=?2 AND status IN ('queued','running')",
                    params![project, id, now()],
                )? != 0)
            })?;
            if changed {
                let _ = run.signal.send(Some(Stop::Cancel));
                return Ok(json!(true));
            }
        }
        self.run(project, id)?;
        Ok(json!(false))
    }

    pub(crate) async fn shutdown(&self) {
        self.state.stopping.store(true, Ordering::Relaxed);
        // Serialize with a start in progress so its supervisor gets this signal too.
        {
            let _guard = self.state.store.lock_harbor().await;
            for active in self.state.active.lock().unwrap().values() {
                if active.signal.borrow().is_none() {
                    let _ = active.signal.send(Some(Stop::Interrupt));
                }
            }
        }
        let _ = tokio::time::timeout(STOP_GRACE + Duration::from_secs(28), async {
            while !self.state.active.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
    }

    pub(crate) async fn purge_keys(&self) -> Result<()> {
        self.shutdown().await;
        let _guard = self.state.store.lock_harbor().await;
        let projects = self.state.store.projects()?;
        for project in &projects {
            let rows = self.state.store.access(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM harbor_runs WHERE project=?1 AND cleanup_pending=1",
                    [&project.id],
                    |row| row.get::<_, i64>(0),
                )?)
            })?;
            if rows > 0 {
                self.state.stopping.store(false, Ordering::Relaxed);
                bail!("Release pending Harbor sandboxes before uninstalling Confuse");
            }
        }
        if let Err(error) = profiles::retry_keychain_cleanup(&self.state.store, None, None) {
            self.state.stopping.store(false, Ordering::Relaxed);
            return Err(error);
        }
        for project in &projects {
            if let Err(error) = profiles::remove_project_keys(&self.state.store, &project.id) {
                self.state.stopping.store(false, Ordering::Relaxed);
                return Err(error);
            }
        }
        Ok(())
    }

    fn run(&self, project: &str, id: &str) -> Result<Run> {
        self.state.store.access(|conn| {
            conn.query_row(
                "SELECT id,name,status,spec,created_at,updated_at,error,cleanup_pending FROM harbor_runs
                 WHERE project=?1 AND id=?2",
                params![project, id],
                read_run,
            ).optional()?.context("Harbor run not found")
        })
    }

    fn list(&self, project: &str, data: &Value) -> Result<Value> {
        let status = optional(data, "status", 25)?;
        let provider = optional(data, "provider", 25)?;
        let query = optional(data, "q", 140)?.to_lowercase();
        let runs = self.state.store.access(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id,name,status,spec,created_at,updated_at,error,cleanup_pending FROM harbor_runs
                WHERE project=?1 AND (?2='' OR status=?2) AND (?3='' OR json_extract(spec,'$.provider')=?3)
                ORDER BY created_at DESC,id DESC"
            )?;
            Ok(stmt.query_map(params![project,status,provider],read_run)?.collect::<Result<Vec<_>,_>>()?)
        })?;
        let mut matching = runs.into_iter().filter(|run| {
            query.is_empty()
                || [&run.name, &run.spec.source, &run.spec.agent]
                    .iter()
                    .any(|value| value.to_lowercase().contains(&query))
        });
        let offset = data["page"].as_u64().unwrap_or(0).min(100_000) as usize * 24;
        let mut page = matching
            .by_ref()
            .skip(offset)
            .take(25)
            .map(|run| self.summary(project, &run))
            .collect::<Vec<_>>();
        let more = page.len() > 24;
        page.truncate(24);
        Ok(json!({"runs":page,"more":more,"statuses":STATES}))
    }

    fn keys_for(&self, project: &str, id: &str) -> Option<Secrets> {
        self.state
            .active
            .lock()
            .unwrap()
            .get(&(project.to_owned(), id.to_owned()))
            .map(|active| active.keys.clone())
    }

    fn summary(&self, project: &str, run: &Run) -> Value {
        let mut view = run.public();
        if let Ok(root) = self.run_root(project, &run.id)
            && let Some(keys) = self
                .keys_for(project, &run.id)
                .or_else(|| root.join("sealed").is_file().then(Secrets::new))
        {
            view["result"] = results::job_result(&root, &keys);
        }
        view
    }

    fn detail(&self, project: &str, run: &Run) -> Result<Value> {
        let mut view = self.summary(project, run);
        if let Ok(root) = self.run_root(project, &run.id) {
            let keys = self
                .keys_for(project, &run.id)
                .or_else(|| root.join("sealed").is_file().then(Secrets::new));
            if let Some(keys) = keys {
                view["trials"] = json!(results::public_trials(&root, &keys, &run.status)?);
            }
            view["canExport"] = json!(root.join("sealed").is_file());
            view["outputDiscarded"] = json!(root.join("public/.output-discarded").is_file());
            if let Ok(manifest) = results::raw_json(&root, Path::new("snapshot/manifest.json")) {
                view["snapshot"] = manifest;
            }
        }
        Ok(view)
    }

    fn cleanup_scope(&self, project: &str, run: &Run) -> Option<Value> {
        if !run.cleanup_pending || matches!(run.status.as_str(), "queued" | "running" | "canceling")
        {
            return None;
        }
        let profile = run.spec.profile.as_ref()?;
        let root = self.run_root(project, &run.id).ok()?;
        let paths = results::sandbox_receipts(&root).ok()?;
        if paths.is_empty() {
            return None;
        }
        let job = root.join("job");
        let mut ids: Vec<_> = paths
            .iter()
            .filter_map(|path| {
                let receipt = results::raw_json(&job, path).ok()?;
                let id = receipt["id"].as_str()?;
                (!id.is_empty()
                    && id.len() <= 200
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)))
                .then(|| id.to_owned())
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Some(json!({"region":profile.region,"template":profile.template,
            "fields":profiles::fields(&profile.provider),"sandboxIds":ids}))
    }

    fn artifact(&self, project: &str, data: &Value) -> Result<Value> {
        let id = identifier(data, "id")?;
        self.run(project, &id)?;
        let root = self.run_root(project, &id)?;
        let keys = self
            .keys_for(project, &id)
            .or_else(|| root.join("sealed").is_file().then(Secrets::new))
            .context("Release interrupted sandboxes to restore run artifacts")?;
        results::artifact(
            &root,
            data["trial"].as_str(),
            field(data, "kind", 20)?,
            &keys,
        )
    }

    pub(crate) fn recover(&self) {
        start_project_cleanup(self.state.store.clone(), None);
        let instance = self.clone();
        tokio::spawn(async move {
            let rows = instance.state.store.access(|conn| {
                let mut stmt =
                    conn.prepare("SELECT project,id,cleanup_pending FROM harbor_runs ORDER BY cleanup_pending DESC")?;
                Ok(stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?)
            });
            if let Ok(rows) = rows {
                for (project, id, pending) in rows {
                    if !pending
                        && !instance.run_root(&project, &id).is_ok_and(|root| {
                            root.join("sealed").is_file() && results::has_raw_output(&root)
                        })
                    {
                        continue;
                    }
                    let mut attempts = 0;
                    while instance
                        .retry_cleanup(&project, &id, None)
                        .await
                        .is_err_and(|error| {
                            error
                                .to_string()
                                .starts_with("The interrupted Harbor worker is still exiting")
                        })
                        && attempts < 24
                    {
                        attempts += 1;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
    }

    async fn retry_cleanup(
        &self,
        project: &str,
        id: &str,
        replacement: Option<&Value>,
    ) -> Result<Value> {
        let (run, root, _lease, receipts) = {
            let _guard = self.state.store.lock_harbor().await;
            let run = self.run(project, id)?;
            let root = self.run_root(project, id)?;
            if matches!(run.status.as_str(), "queued" | "running" | "canceling")
                || self
                    .state
                    .active
                    .lock()
                    .unwrap()
                    .contains_key(&(project.to_owned(), id.to_owned()))
            {
                bail!("This run is still active");
            }
            if !run.cleanup_pending
                && !(root.join("sealed").is_file() && results::has_raw_output(&root))
            {
                return Ok(json!(true));
            }
            let lease = try_file_lease(&root.join(".running.lock"))?.context(
                "The interrupted Harbor worker is still exiting. Retry sandbox cleanup shortly.",
            )?;
            let receipts = !results::sandbox_receipts(&root)?.is_empty();
            if !run.cleanup_pending {
                self.update(project, id, &run.status, run.error.as_deref(), true)?;
            }
            (run, root, lease, receipts)
        };
        let needs_archive = !results::archive_prepared(&root);
        let replacement = replacement
            .map(|data| {
                let profile = run
                    .spec
                    .profile
                    .as_ref()
                    .filter(|_| receipts)
                    .context("This run has no cloud sandbox receipts awaiting cleanup")?;
                let keys = profiles::replacement_keys(&profile.provider, data)?;
                Ok::<_, anyhow::Error>((profile, keys, data["confirmedAbsent"] == true))
            })
            .transpose()?;
        let load_original = async {
            let Some(profile) = &run.spec.profile else {
                return Ok(Secrets::new());
            };
            let (owner, profile) = (project.to_owned(), profile.clone());
            tokio::task::spawn_blocking(move || profiles::get_keys(&owner, &profile)).await?
        };
        let (release, original) = if let Some((profile, keys, absent)) = replacement {
            let release = self
                .release_sandboxes(&root, &keys, Some((profile, absent)))
                .await;
            let original = if needs_archive {
                load_original.await.ok()
            } else {
                None
            };
            (release, original)
        } else if receipts || needs_archive {
            match load_original.await {
                Ok(keys) => (self.release_sandboxes(&root, &keys, None).await, Some(keys)),
                Err(error) => (if receipts { Err(error) } else { Ok(()) }, None),
            }
        } else {
            (Ok(()), None)
        };
        // Only the original run credentials can make its raw output safe to keep.
        let keys = match original {
            Some(keys) if needs_archive => {
                self.recovery_redaction_keys(project, &run, keys).await.ok()
            }
            _ => None,
        };
        let status = run.status.clone();
        let seal =
            tokio::task::spawn_blocking(move || results::seal(&root, keys.as_ref(), &status))
                .await?;
        self.update(
            project,
            id,
            &run.status,
            run.error.as_deref(),
            release.is_err() || seal.is_err(),
        )?;
        release?;
        seal?;
        Ok(json!(true))
    }

    async fn recovery_redaction_keys(
        &self,
        project: &str,
        run: &Run,
        mut keys: Secrets,
    ) -> Result<Secrets> {
        if let Some(model) = run
            .spec
            .model
            .as_ref()
            .filter(|model| model["hasKey"] == true)
        {
            // Legacy runs cannot prove whether a model credential was rotated since launch.
            if run.spec.key_fingerprint.is_none() {
                bail!("The original model credential cannot be verified");
            }
            let provider = self
                .state
                .store
                .provider(project, field(model, "id", 160)?)?;
            let (_, secret) = provider.harbor_config(project, &run.spec.agent).await?;
            if let Some(secret) = secret {
                keys.insert("CONFUSE_MODEL_KEY".to_owned(), secret);
            }
        }
        if let Some(expected) = &run.spec.key_fingerprint
            && *expected != key_fingerprint(&run.id, &keys)
        {
            bail!("The original Harbor credentials cannot be verified");
        }
        Ok(keys)
    }
}

fn read_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    let spec: String = row.get(3)?;
    let spec = serde_json::from_str(&spec).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(Run {
        id: row.get(0)?,
        name: row.get(1)?,
        status: row.get(2)?,
        spec,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        error: row.get(6)?,
        cleanup_pending: row.get(7)?,
    })
}

fn check_launch_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        bail!(LAUNCH_EXPIRED);
    }
    Ok(())
}

fn copy_snapshot(source: &Path, destination: &Path, deadline: Instant) -> Result<()> {
    check_launch_deadline(deadline)?;
    private_dir(destination)?;
    for entry in fs::read_dir(source)? {
        check_launch_deadline(deadline)?;
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = destination.join(entry.file_name());
        if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        } else if kind.is_dir() {
            copy_snapshot(&entry.path(), &target, deadline)?;
            let mode = entry.metadata()?.permissions().mode() & 0o777;
            fs::set_permissions(target, fs::Permissions::from_mode(mode))?;
        } else {
            bail!("The task snapshot contains an unsupported file");
        }
    }
    Ok(())
}

impl Stop {
    fn status(self) -> &'static str {
        match self {
            Self::Cancel => "canceled",
            Self::Interrupt => "interrupted",
        }
    }
}

fn signal_pid(pid: Option<u32>, signal: i32, group: bool) {
    if let Some(pid) = pid {
        let pid = pid as i32;
        unsafe {
            libc::kill(if group { -pid } else { pid }, signal);
        }
    }
}

async fn stop_child(child: &mut Child) {
    let pid = child.id();
    signal_pid(pid, libc::SIGINT, false);
    let _ = tokio::time::timeout(STOP_GRACE, child.wait()).await;
    signal_pid(pid, libc::SIGKILL, true);
    let _ = child.wait().await;
}

pub(crate) fn ensure_project_deletable(store: &Store, project: &str) -> Result<()> {
    store.access(|conn| {
        let pending: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM harbor_runs WHERE project=?1 AND (cleanup_pending=1 OR status IN ('queued','running','canceling')))",
            [project], |row| row.get(0),
        )?;
        if pending { bail!("Finish Harbor runs and release their sandboxes before deleting this project"); }
        Ok(())
    })
}

pub(crate) fn schedule_project_cleanup(tx: &Transaction<'_>, project: &str) -> Result<()> {
    // Keep cleanup identities after the project's foreign-key cascades.
    tx.execute(
        "INSERT OR IGNORE INTO harbor_keychain_cleanup(project,provider,generation)
         SELECT project,provider,generation FROM harbor_profiles WHERE project=?1",
        [project],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO harbor_project_cleanup(project) VALUES(?1)",
        [project],
    )?;
    Ok(())
}

fn remove_deleted_project_files(store: &Store, only: Option<&str>) -> Result<()> {
    let (root, pending) = store.access(|conn| {
        let root = conn
            .path()
            .filter(|path| !path.is_empty())
            .and_then(|path| Path::new(path).parent())
            .map(|path| path.join("Harbor"));
        let mut stmt = conn.prepare(
            "SELECT c.project FROM harbor_project_cleanup c WHERE (?1 IS NULL OR c.project=?1)
             AND NOT EXISTS(SELECT 1 FROM projects p WHERE p.id=c.project)",
        )?;
        let pending = stmt
            .query_map([only], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((root, pending))
    })?;
    for project in pending {
        if let Some(root) = &root
            && let Err(error) =
                project_directory(root, &project).and_then(|path| remove_directory(&path))
        {
            eprintln!("Harbor could not remove a deleted project's files: {error}");
            continue;
        }
        store.access(|conn| {
            conn.execute(
                "DELETE FROM harbor_project_cleanup WHERE project=?1",
                [&project],
            )?;
            Ok(())
        })?;
    }
    Ok(())
}

pub(crate) fn start_project_cleanup(store: Store, project: Option<String>) {
    let files_store = store.clone();
    let files_project = project.clone();
    // Only deleted project IDs are queued, so filesystem cleanup can run beside launches.
    tokio::task::spawn_blocking(move || {
        if let Err(error) = remove_deleted_project_files(&files_store, files_project.as_deref()) {
            eprintln!("Harbor project file cleanup is pending: {error}");
        }
    });
    tokio::spawn(async move {
        let _guard = store.lock_harbor().await;
        let cleanup = store.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = profiles::retry_keychain_cleanup(&cleanup, project.as_deref(), None)
            {
                eprintln!("Harbor Keychain cleanup is pending: {error}");
            }
        })
        .await;
    });
}
