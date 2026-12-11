use super::profiles::Secrets;
use crate::model::stable_id;
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{BufReader, ErrorKind, Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

const JSON_LIMIT: u64 = 4 * 1024 * 1024;
const LOG_LIMIT: u64 = 180_000;
const TRIAL_INDEX: &str = "trial-index.json";
const TRIAL_RECORD: &str = "result.json";
static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(\bbearer +[^\s\"',;\\]+|\b(?:sk-(?:ant-)?|e2b_|e2b_apikey_)[a-z0-9_\-]{8,}|\b(?:api[_-]?key|token[_-]?secret|authorization|password)\s*[:=]\s*["']?[^\s"',;\\]+)"#).unwrap()
});

pub(super) fn redact(input: &str, keys: &Secrets) -> String {
    let mut redacted = input.to_owned();
    for secret in keys.values().filter(|value| !value.is_empty()) {
        redacted = redacted.replace(secret.as_str(), "[REDACTED]");
        if let Ok(escaped) = serde_json::to_string(secret) {
            redacted = redacted.replace(&escaped[1..escaped.len() - 1], "[REDACTED]");
        }
    }
    SENSITIVE.replace_all(&redacted, "[REDACTED]").into_owned()
}

fn sanitized(value: Value, keys: &Secrets) -> Value {
    match value {
        Value::String(value) => json!(redact(&value, keys)),
        Value::Array(values) => {
            Value::Array(values.into_iter().map(|v| sanitized(v, keys)).collect())
        }
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(key, value)| {
                    let normalized = key.to_ascii_lowercase().replace(['-', '_'], "");
                    let value = if [
                        "apikey",
                        "authorization",
                        "secret",
                        "password",
                        "accesstoken",
                    ]
                    .iter()
                    .any(|s| normalized.ends_with(s))
                    {
                        json!("[REDACTED]")
                    } else {
                        sanitized(value, keys)
                    };
                    (redact(&key, keys), value)
                })
                .collect(),
        ),
        value => value,
    }
}

fn open_relative(root: &Path, path: &Path) -> Result<File> {
    let mut directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(root)?;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            bail!("Invalid artifact path")
        };
        let name = CString::new(name.as_encoded_bytes())?;
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if parts.peek().is_some() {
                libc::O_DIRECTORY
            } else {
                0
            };
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd == -1 {
            return Err(std::io::Error::last_os_error().into());
        }
        directory = unsafe { File::from_raw_fd(fd) };
    }
    if !directory.metadata()?.is_file() {
        bail!("Artifact is not a regular file");
    }
    Ok(directory)
}

pub(super) fn raw_json(root: &Path, path: &Path) -> Result<Value> {
    let mut output = Vec::new();
    open_relative(root, path)?
        .take(JSON_LIMIT + 1)
        .read_to_end(&mut output)?;
    if output.len() as u64 > JSON_LIMIT {
        bail!("Harbor result exceeds the display limit");
    }
    Ok(serde_json::from_slice(&output)?)
}

fn result_source(root: &Path) -> PathBuf {
    if root.join("sealed").is_file() {
        root.join("public")
    } else {
        root.join("job")
    }
}

pub(super) fn job_result(root: &Path, keys: &Secrets) -> Value {
    let value = raw_json(&result_source(root), Path::new("result.json")).unwrap_or(Value::Null);
    if value.is_null() {
        return value;
    }
    let stats = &value["stats"];
    let clean = |field: &Value| sanitized(field.clone(), keys);
    json!({
        "n_total_trials":value["n_total_trials"].as_u64(),
        "started_at":clean(&value["started_at"]),
        "finished_at":clean(&value["finished_at"]),
        "stats":{
            "n_completed_trials":stats["n_completed_trials"].as_u64(),
            "n_errored_trials":stats["n_errored_trials"].as_u64(),
            "n_running_trials":stats["n_running_trials"].as_u64(),
            "n_pending_trials":stats["n_pending_trials"].as_u64(),
            "n_cancelled_trials":stats["n_cancelled_trials"].as_u64(),
            "n_input_tokens":stats["n_input_tokens"].as_u64(),
            "n_output_tokens":stats["n_output_tokens"].as_u64(),
            "n_cache_tokens":stats["n_cache_tokens"].as_u64(),
            "cost_usd":stats["cost_usd"].as_f64(),
        },
    })
}

pub(super) fn valid_trial(value: &str) -> bool {
    !value.is_empty()
        && value.len() < 250
        && value != "."
        && value != ".."
        && !value
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
}

fn trial_id(root: &Path, name: &str) -> String {
    let run = root.file_name().and_then(OsStr::to_str).unwrap_or_default();
    stable_id(&["harbor-trial", run, name], 16)
}

fn trial_status<'a>(status: &'a str, run_status: &'a str) -> &'a str {
    if status == "running"
        && matches!(
            run_status,
            "completed" | "failed" | "canceled" | "interrupted"
        )
    {
        run_status
    } else {
        status
    }
}

fn trial_names(root: &Path) -> impl Iterator<Item = String> {
    let job = root.join("job");
    fs::symlink_metadata(&job)
        .ok()
        .filter(|info| info.is_dir())
        .and_then(|_| fs::read_dir(job).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| valid_trial(name))
}

fn trial_usage(agent: &Value, steps: &[Value]) -> Value {
    let contexts: Vec<_> = if agent.is_null() {
        steps
            .iter()
            .filter_map(|step| step.get("agent_result"))
            .collect()
    } else {
        vec![agent]
    };
    let tokens = |field: &str| {
        contexts
            .iter()
            .filter_map(|context| context[field].as_u64())
            .reduce(u64::saturating_add)
    };
    let cost = contexts
        .iter()
        .filter_map(|context| context["cost_usd"].as_f64())
        .reduce(|total, value| total + value);
    json!({
        "input":tokens("n_input_tokens"),
        "output":tokens("n_output_tokens"),
        "cache":tokens("n_cache_tokens"),
        "cost":cost,
    })
}

fn trial_result(root: &Path, trial: &str, keys: &Secrets, run_status: &str) -> Value {
    let path = root.join("job");
    let relative = Path::new(trial).join("result.json");
    let item = raw_json(&path, &relative).unwrap_or(Value::Null);
    let config = raw_json(&path, &Path::new(trial).join("config.json")).unwrap_or(Value::Null);
    let task = item["task_name"]
        .as_str()
        .or_else(|| {
            config["task"]["path"]
                .as_str()
                .and_then(|value| value.rsplit('/').next())
        })
        .unwrap_or_else(|| trial.split("__").next().unwrap_or(trial));
    let agent = &item["agent_result"];
    let steps = item["step_results"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let exception = &item["exception_info"];
    let status = if exception["exception_type"] == "CancelledError" {
        if run_status == "interrupted" {
            "interrupted"
        } else {
            "canceled"
        }
    } else if exception.is_object()
        || steps
            .iter()
            .any(|step| step["exception_info"]["exception_type"].is_string())
    {
        "failed"
    } else if item["finished_at"].is_string() {
        "completed"
    } else {
        "running"
    };
    let usage = trial_usage(agent, steps);
    let clean = |value: &Value| sanitized(value.clone(), keys);
    let steps: Vec<_> = steps
        .iter()
        .map(|step| {
            json!({
                "name":clean(&step["step_name"]),
                "rewards":clean(&step["verifier_result"]["rewards"]),
                "error":clean(&step["exception_info"]["exception_type"]),
            })
        })
        .collect();
    // The opaque ID and fixed field names also remain stable for short credentials.
    json!({
        "id":trial_id(root, trial),
        "task":redact(task, keys),
        "status":trial_status(status, run_status),
        "startedAt":clean(&item["started_at"]),
        "finishedAt":clean(&item["finished_at"]),
        "timing":{
            "environment":clean(&item["environment_setup"]),
            "setup":clean(&item["agent_setup"]),
            "agent":clean(&item["agent_execution"]),
            "verifier":clean(&item["verifier"]),
        },
        "rewards":clean(&item["verifier_result"]["rewards"]),
        "steps":steps,
        "agentVersion":clean(&item["agent_info"]["version"]),
        "usage":usage,
        "error":exception["exception_message"].as_str().map(|message| {
            redact(message, keys).chars().take(2_000).collect::<String>()
        }),
    })
}

const ARTIFACTS: &[(&str, &[&str])] = &[
    ("trial", &["trial.log", "exception.txt"]),
    (
        "agent",
        &[
            "agent/command-0/stdout.txt",
            "agent/agent.log",
            "agent/claude-code.txt",
            "agent/codex.txt",
            "agent/oracle.txt",
            "agent/terminus_2.pane",
            "agent/stdout.txt",
            "agent/setup/stdout.txt",
        ],
    ),
    (
        "verifier",
        &[
            "verifier/test-stdout.txt",
            "verifier/test-stderr.txt",
            "verifier/stdout.txt",
            "verifier/reward.txt",
        ],
    ),
    ("atif", &["agent/trajectory.json", "agent/atif.json"]),
];

pub(super) fn artifact(
    root: &Path,
    trial: Option<&str>,
    kind: &str,
    keys: &Secrets,
) -> Result<Value> {
    if kind == "run" && trial.is_none() {
        let file = if root.join("sealed").is_file() {
            "public/runner.log"
        } else {
            "runner.log"
        };
        let value = text_file(root, Path::new(file), keys, false).unwrap_or_default();
        return Ok(json!({"text":value, "available":!value.is_empty()}));
    }
    let trial = trial
        .filter(|id| valid_trial(id))
        .context("Invalid trial identifier")?;
    let (_, paths) = ARTIFACTS
        .iter()
        .find(|(name, _)| *name == kind)
        .context("Unknown Harbor artifact")?;
    if root.join("sealed").is_file() {
        return Ok(raw_json(
            &root.join("public"),
            &Path::new(trial).join(format!("{kind}.json")),
        )
        .unwrap_or_else(|_| json!({"text":"","available":false})));
    }
    let Some(name) = trial_names(root).find(|name| trial_id(root, name) == trial) else {
        return Ok(json!({"available":false, "entries":[]}));
    };
    Ok(read_trial_artifact(root, &name, kind, paths, keys))
}

fn read_trial_artifact(
    root: &Path,
    trial: &str,
    kind: &str,
    paths: &[&str],
    keys: &Secrets,
) -> Value {
    let output_root = root.join("job");
    let directory = Path::new(trial);
    let mut files = paths.iter().map(PathBuf::from).collect::<Vec<_>>();
    // Harbor stores multi-step logs under the same allowlisted paths per step.
    if let Ok(steps) = fs::read_dir(output_root.join(directory).join("steps")) {
        for step in steps.flatten().take(32) {
            let name = step.file_name();
            if name.to_str().is_some_and(valid_trial)
                && step.file_type().is_ok_and(|ty| ty.is_dir())
            {
                files.extend(
                    paths
                        .iter()
                        .map(|path| Path::new("steps").join(&name).join(path)),
                );
            }
        }
    }
    let mut entries = Vec::new();
    let mut size = 0;
    for relative in files {
        if size > JSON_LIMIT / 2 {
            break;
        }
        if let Ok(value) = text_file(
            &output_root,
            &directory.join(&relative),
            keys,
            kind == "atif",
        ) && !value.is_empty()
        {
            size += value.len() as u64;
            let label = if relative.starts_with("steps") {
                redact(&relative.to_string_lossy(), keys)
            } else {
                relative.to_string_lossy().into_owned()
            };
            entries.push(json!({"file":label,"text":value}));
        }
    }
    json!({"available":!entries.is_empty(),"entries":entries})
}

fn text_file(root: &Path, path: &Path, keys: &Secrets, json_only: bool) -> Result<String> {
    if json_only {
        let mut input = Vec::new();
        open_relative(root, path)?
            .take(JSON_LIMIT / 3 + 1)
            .read_to_end(&mut input)?;
        if input.len() as u64 > JSON_LIMIT / 3 {
            bail!("ATIF exceeds the display limit")
        }
        let safe = sanitized(serde_json::from_slice(&input)?, keys);
        return Ok(serde_json::to_string_pretty(&safe)?);
    }
    let mut file = open_relative(root, path)?;
    let size = file.metadata()?.len();
    let lookback = keys
        .values()
        .map(|key| key.len() as u64 * 2)
        .max()
        .unwrap_or(0);
    let skip = size.saturating_sub(LOG_LIMIT + lookback);
    file.seek(SeekFrom::Start(skip))?;
    let mut bytes = Vec::new();
    file.take(LOG_LIMIT + lookback).read_to_end(&mut bytes)?;
    let clean = redact(&String::from_utf8_lossy(&bytes), keys);
    // Drop any partial line at the truncation boundary, including partial secrets.
    Ok(if skip > 0 {
        clean
            .split_once('\n')
            .map(|(_, tail)| tail.to_owned())
            .unwrap_or_default()
    } else {
        clean
    })
}

pub(super) fn archive_prepared(root: &Path) -> bool {
    root.join("sealed").is_file() || root.join(".archive-ready").is_file()
}

pub(super) fn has_raw_output(root: &Path) -> bool {
    ["runner.log", "job"]
        .iter()
        .any(|name| fs::symlink_metadata(root.join(name)).is_ok())
}

fn receipt_name(name: &OsStr) -> bool {
    name == ".confuse-sandbox.json"
        || name
            .to_str()
            .and_then(|name| name.strip_prefix(".confuse-owned-")?.strip_suffix(".json"))
            .is_some_and(|digest| {
                digest.len() == 24 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
}

pub(super) fn sandbox_receipts(root: &Path) -> Result<Vec<PathBuf>> {
    let job = root.join("job");
    match fs::symlink_metadata(&job) {
        Ok(info) if !info.is_dir() => return Ok(Vec::new()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => {
            result?;
        }
    }
    let mut receipts = Vec::new();
    for trial in fs::read_dir(job)? {
        let trial = trial?;
        if trial.file_type()?.is_dir() {
            for entry in fs::read_dir(trial.path())? {
                let entry = entry?;
                if receipt_name(&entry.file_name()) && entry.file_type()?.is_file() {
                    receipts.push(Path::new(&trial.file_name()).join(entry.file_name()));
                }
            }
        }
    }
    Ok(receipts)
}

fn missing_ok(result: std::io::Result<()>) -> Result<()> {
    match result {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

fn remove_output(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_dir() => missing_ok(fs::remove_dir_all(path)),
        Ok(_) => missing_ok(fs::remove_file(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn discard_raw_output(root: &Path) -> Result<()> {
    remove_output(&root.join("runner.log"))?;
    let job = root.join("job");
    if sandbox_receipts(root)?.is_empty() {
        return remove_output(&job);
    }
    for trial in fs::read_dir(&job)? {
        let trial = trial?;
        if !trial.file_type()?.is_dir() {
            remove_output(&trial.path())?;
            continue;
        }
        let mut keep = false;
        for entry in fs::read_dir(trial.path())? {
            let entry = entry?;
            // Harbor writes these receipts at the trial root, outside the guest's mounts.
            if receipt_name(&entry.file_name()) && entry.file_type()?.is_file() {
                keep = true;
            } else {
                remove_output(&entry.path())?;
            }
        }
        if !keep {
            missing_ok(fs::remove_dir(trial.path()))?;
        }
    }
    Ok(())
}

pub(super) fn seal(root: &Path, keys: Option<&Secrets>, run_status: &str) -> Result<()> {
    if !archive_prepared(root) {
        let public = root.join("public");
        remove_output(&public)?;
        fs::create_dir(&public)?;
        if let Some(keys) = keys {
            write_archive(root, &public, keys, run_status)?;
        } else {
            fs::write(public.join(".output-discarded"), [])?;
        }
        // A retry can finish purging raw files after the safe archive is complete.
        fs::write(root.join(".archive-ready"), [])?;
    }
    discard_raw_output(root)?;
    fs::write(root.join("sealed"), [])?;
    missing_ok(fs::remove_file(root.join(".archive-ready")))?;
    Ok(())
}

fn write_archive(root: &Path, public: &Path, keys: &Secrets, run_status: &str) -> Result<()> {
    fs::write(
        public.join("result.json"),
        serde_json::to_vec(&job_result(root, keys))?,
    )?;
    fs::write(
        public.join("runner.log"),
        artifact(root, None, "run", keys)?["text"]
            .as_str()
            .unwrap_or_default(),
    )?;
    let mut ids = Vec::new();
    for name in trial_names(root) {
        let row = trial_result(root, &name, keys, run_status);
        let id = trial_id(root, &name);
        let destination = public.join(&id);
        fs::create_dir(&destination)?;
        fs::write(destination.join(TRIAL_RECORD), serde_json::to_vec(&row)?)?;
        for (kind, paths) in ARTIFACTS {
            fs::write(
                destination.join(format!("{kind}.json")),
                serde_json::to_vec(&read_trial_artifact(root, &name, kind, paths, keys))?,
            )?;
        }
        ids.push(id);
    }
    fs::write(public.join(TRIAL_INDEX), serde_json::to_vec(&ids)?)?;
    Ok(())
}

fn sort_trials(trials: &mut [Value]) {
    trials.sort_by(|left, right| {
        left["task"]
            .as_str()
            .cmp(&right["task"].as_str())
            .then_with(|| left["id"].as_str().cmp(&right["id"].as_str()))
    });
}

fn archived_trials(public: &Path) -> Result<Vec<Value>> {
    if public.join(".output-discarded").is_file() {
        return Ok(Vec::new());
    }
    if !public.join(TRIAL_INDEX).is_file() {
        // Older versions stored all redacted trials together. The raw-input size
        // limit does not apply to these application-written archives.
        let archive = open_relative(public, Path::new("trials.json"))?;
        return Ok(serde_json::from_reader(BufReader::new(archive))?);
    }
    let ids: Vec<String> = serde_json::from_value(raw_json(public, Path::new(TRIAL_INDEX))?)?;
    ids.iter()
        .map(|id| {
            if !valid_trial(id) {
                bail!("Invalid trial identifier");
            }
            let row = open_relative(public, &Path::new(id).join(TRIAL_RECORD))?;
            Ok(serde_json::from_reader(BufReader::new(row))?)
        })
        .collect()
}

pub(super) fn public_trials(root: &Path, keys: &Secrets, run_status: &str) -> Result<Vec<Value>> {
    let mut items = if root.join("sealed").is_file() {
        let mut items = archived_trials(&root.join("public"))
            .context("Harbor could not read the sealed trial results")?;
        for item in &mut items {
            if item["status"] == "running" {
                item["status"] = json!(trial_status("running", run_status));
            }
        }
        items
    } else {
        trial_names(root)
            .map(|name| trial_result(root, &name, keys, run_status))
            .collect()
    };
    sort_trials(&mut items);
    Ok(items)
}

pub(super) fn csv(items: &[Value]) -> String {
    let mut output = String::from(
        "trial,task,status,started_at,finished_at,rewards,input_tokens,output_tokens,cache_tokens,cost_usd\n",
    );
    for trial in items {
        let columns = [
            &trial["id"],
            &trial["task"],
            &trial["status"],
            &trial["startedAt"],
            &trial["finishedAt"],
            &trial["rewards"],
            &trial["usage"]["input"],
            &trial["usage"]["output"],
            &trial["usage"]["cache"],
            &trial["usage"]["cost"],
        ];
        let row = columns
            .iter()
            .map(|value| {
                let mut cell = match value {
                    Value::Null => String::new(),
                    Value::String(text) => text.clone(),
                    value => value.to_string(),
                };
                if value.is_string()
                    && cell
                        .trim_start_matches([' ', '\t', '\r', '\n'])
                        .starts_with(['=', '+', '-', '@'])
                {
                    cell.insert(0, '\'');
                }
                format!("\"{}\"", cell.replace('"', "\"\""))
            })
            .collect::<Vec<_>>();
        output += &row.join(",");
        output.push('\n');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminus_pane_survives_sealing_as_a_redacted_agent_log() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let path = root.join("job/fixture/agent");
        fs::create_dir_all(&path)?;
        fs::write(
            path.join("terminus_2.pane"),
            "terminal output with fixture-key\n",
        )?;
        let keys = Secrets::from([("CONFUSE_MODEL_KEY".into(), "fixture-key".into())]);
        let id = trial_id(root, "fixture");
        let expected = json!({"available":true,"entries":[{
            "file":"agent/terminus_2.pane","text":"terminal output with [REDACTED]\n"
        }]});
        assert_eq!(artifact(root, Some(&id), "agent", &keys)?, expected);
        seal(root, Some(&keys), "completed")?;
        assert!(!root.join("job").exists());
        assert_eq!(
            artifact(root, Some(&id), "agent", &Secrets::new())?,
            expected
        );
        Ok(())
    }

    #[test]
    fn step_usage_is_aggregated_in_detail_archive_and_csv() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let trials = [
            (
                "steps",
                json!({
                    "agent_result":null,
                    "step_results":[
                        {"agent_result":{"n_input_tokens":12,"n_cache_tokens":5,"cost_usd":0.25}},
                        {"agent_result":null},
                        {"agent_result":{"n_input_tokens":30,"n_output_tokens":0,"cost_usd":0.75}},
                    ],
                }),
            ),
            (
                "top",
                json!({
                    "agent_result":{"n_input_tokens":0,"cost_usd":0.0},
                    "step_results":[{"agent_result":{"n_input_tokens":5,"n_output_tokens":5,"cost_usd":2.0}}],
                }),
            ),
            ("unknown", json!({"step_results":[{"agent_result":null}]})),
        ];
        for (name, result) in trials {
            let trial = root.join("job").join(name);
            fs::create_dir_all(&trial)?;
            fs::write(trial.join("result.json"), serde_json::to_vec(&result)?)?;
        }
        let keys = Secrets::new();
        let live = public_trials(root, &keys, "completed")?;
        assert_eq!(
            live[0]["usage"],
            json!({"input":42,"output":0,"cache":5,"cost":1.0})
        );
        assert_eq!(
            live[1]["usage"],
            json!({"input":0,"output":null,"cache":null,"cost":0.0})
        );
        assert_eq!(
            live[2]["usage"],
            json!({"input":null,"output":null,"cache":null,"cost":null})
        );

        seal(root, Some(&keys), "completed")?;
        let sealed = public_trials(root, &keys, "completed")?;
        assert_eq!(sealed, live);
        let export = csv(&sealed);
        assert!(
            export
                .lines()
                .nth(1)
                .unwrap()
                .ends_with(r#""42","0","5","1.0""#)
        );
        Ok(())
    }

    #[test]
    fn artifact_reads_do_not_follow_links_and_exports_mask_credentials() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let outside = tempfile::NamedTempFile::new()?;
        fs::create_dir(temp.path().join("job"))?;
        fs::create_dir(temp.path().join("job/trial"))?;
        std::os::unix::fs::symlink(outside.path(), temp.path().join("job/trial/trial.log"))?;
        let trial_id = trial_id(temp.path(), "trial");
        assert_eq!(
            artifact(temp.path(), Some(&trial_id), "trial", &Secrets::new())?["available"],
            false
        );
        assert_eq!(
            redact(
                "secret-value and Bearer abc",
                &Secrets::from([("KEY".into(), "secret-value".into())])
            ),
            "[REDACTED] and [REDACTED]"
        );
        assert!(csv(&[json!({"task":"  =SUM(A1)"})]).contains("'  =SUM"));
        Ok(())
    }

    #[test]
    fn seal_retires_raw_outputs_and_keeps_the_redacted_archive_and_receipt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let raw_name = "task__at";
        let public_id = trial_id(root, raw_name);
        let trial = root.join("job").join(raw_name);
        let keys = Secrets::from([("CONFUSE_MODEL_KEY".into(), "at".into())]);
        fs::create_dir_all(trial.join("agent"))?;
        fs::create_dir_all(trial.join("verifier"))?;
        fs::write(root.join("runner.log"), "runner at")?;
        fs::write(trial.join("agent/agent.log"), "agent at")?;
        fs::write(trial.join("verifier/stdout.txt"), "verifier at")?;
        fs::write(trial.join("agent/binary-output"), b"\0at")?;
        fs::write(
            root.join("job/result.json"),
            r#"{"n_total_trials":1,"stats":{"n_errored_trials":1}}"#,
        )?;
        fs::write(
            trial.join("result.json"),
            r#"{"task_name":"test","exception_info":{"exception_message":"at"}}"#,
        )?;
        fs::write(trial.join(".confuse-arbitrary.json"), "at")?;
        let receipt = trial.join(".confuse-sandbox.json");
        fs::write(
            &receipt,
            r#"{"id":"sandbox-1","profile":{"provider":"aliyun"}}"#,
        )?;
        let outside = tempfile::NamedTempFile::new()?;
        std::os::unix::fs::symlink(outside.path(), trial.join("untrusted-link"))?;

        let live = public_trials(root, &keys, "running")?;
        assert_eq!(live[0]["id"], public_id);
        assert!(!public_id.contains("at"));
        assert_eq!(
            artifact(root, Some(&public_id), "agent", &keys)?["entries"][0]["text"],
            "agent [REDACTED]"
        );

        seal(root, Some(&keys), "failed")?;
        assert!(root.join("sealed").is_file());
        assert!(!root.join("runner.log").exists());
        assert!(outside.path().exists());
        assert_eq!(
            fs::read_dir(&trial)?
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>(),
            std::slice::from_ref(&receipt),
        );
        let no_keys = Secrets::new();
        assert_eq!(job_result(root, &no_keys)["stats"]["n_errored_trials"], 1);
        assert_eq!(
            artifact(root, None, "run", &no_keys)?["text"],
            "runner [REDACTED]"
        );
        assert_eq!(
            artifact(root, Some(&public_id), "agent", &no_keys)?["entries"][0]["text"],
            "agent [REDACTED]"
        );
        assert_eq!(
            artifact(root, Some(&public_id), "verifier", &no_keys)?["entries"][0]["text"],
            "verifier [REDACTED]"
        );
        assert_eq!(public_trials(root, &no_keys, "failed")?, live);
        assert_eq!(live[0]["error"], "[REDACTED]");

        fs::remove_file(receipt)?;
        seal(root, None, "failed")?;
        assert!(!root.join("job").exists());
        assert_eq!(public_trials(root, &no_keys, "failed")?, live);
        Ok(())
    }

    #[test]
    fn a_seal_retry_keeps_the_archive_if_purging_was_interrupted() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir(root.join("public"))?;
        fs::write(root.join("runner.log"), "raw credential")?;
        write_archive(
            root,
            &root.join("public"),
            &Secrets::from([("KEY".into(), "raw credential".into())]),
            "interrupted",
        )?;
        fs::write(root.join(".archive-ready"), [])?;

        seal(root, None, "interrupted")?;
        assert!(!root.join("runner.log").exists());
        assert!(!root.join("public/.output-discarded").exists());
        assert_eq!(
            artifact(root, None, "run", &Secrets::new())?["text"],
            "[REDACTED]"
        );
        Ok(())
    }

    #[test]
    fn archive_and_csv_only_change_unfinished_trials_to_the_run_status() -> Result<()> {
        let keys = Secrets::new();
        for run_status in ["canceled", "interrupted"] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let trials = [
                ("completed", json!({"finished_at":"2026-12-03T00:00:00Z"})),
                (
                    "failed",
                    json!({"exception_info":{"exception_message":"fixture error"}}),
                ),
                (
                    "stopped",
                    json!({"finished_at":"2026-12-03T00:00:00Z",
                        "exception_info":{"exception_type":"CancelledError"}}),
                ),
                ("unfinished", json!({"started_at":"2026-12-03T00:00:00Z"})),
            ];
            for (task, result) in trials {
                let directory = root.join("job").join(format!("{task}__fixture"));
                fs::create_dir_all(&directory)?;
                fs::write(directory.join("result.json"), serde_json::to_vec(&result)?)?;
            }
            assert_eq!(
                public_trials(root, &keys, "running")?[3]["status"],
                "running"
            );

            seal(root, Some(&keys), run_status)?;
            let archived = public_trials(root, &keys, "running")?;
            assert_eq!(archived[0]["status"], "completed");
            assert_eq!(archived[1]["status"], "failed");
            assert_eq!(archived[2]["status"], run_status);
            assert_eq!(archived[3]["status"], run_status);
            let exported = public_trials(root, &keys, run_status)?;
            assert_eq!(exported, archived);
            assert!(csv(&exported).contains(&format!("\"unfinished\",\"{run_status}\"")));
        }
        Ok(())
    }

    #[test]
    fn legacy_archive_keeps_its_log_id_and_uses_the_run_status() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir_all(root.join("public/legacy-trial"))?;
        fs::write(root.join("sealed"), [])?;
        fs::write(
            root.join("public/trials.json"),
            r#"[{"id":"legacy-trial","status":"running"}]"#,
        )?;
        fs::write(
            root.join("public/legacy-trial/agent.json"),
            r#"{"available":true}"#,
        )?;
        let keys = Secrets::new();
        let rows = public_trials(root, &keys, "interrupted")?;
        assert_eq!(rows[0]["status"], "interrupted");
        assert_eq!(rows[0]["id"], "legacy-trial");
        assert_eq!(
            artifact(root, Some("legacy-trial"), "agent", &keys)?["available"],
            true
        );
        Ok(())
    }

    #[test]
    fn trial_error_is_redacted_before_the_display_limit() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let trial = root.join("job/task__fixture");
        fs::create_dir_all(&trial)?;
        let key = "sample-custom-credential";
        let message = format!("{}{key}", "界".repeat(1_993));
        let keys = Secrets::from([("CONFUSE_MODEL_KEY".to_owned(), key.to_owned())]);
        fs::write(
            trial.join("result.json"),
            serde_json::to_vec(&json!({"exception_info":{"exception_message":message}}))?,
        )?;
        seal(root, Some(&keys), "failed")?;
        let rows = public_trials(root, &Secrets::new(), "failed")?;
        let error = rows[0]["error"].as_str().unwrap();
        assert_eq!(error.chars().count(), 2_000);
        assert!(error.ends_with("[REDACT"));
        assert!(!error.contains("sample-"));
        Ok(())
    }

    #[test]
    fn both_archive_formats_load_trials_with_combined_results_over_four_mib() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let note = "x".repeat(JSON_LIMIT as usize / 2 + 32);
        let names = ["first", "second"];
        for name in names {
            let trial = root.join("job").join(name);
            fs::create_dir_all(&trial)?;
            let result = json!({"task_name":name,"finished_at":"2026-12-03T00:00:00Z",
                "step_results":[{"step_name":note}]});
            fs::write(trial.join("result.json"), serde_json::to_vec(&result)?)?;
        }
        let keys = Secrets::new();
        seal(root, Some(&keys), "completed")?;
        assert!(!root.join("job").exists());
        let published = public_trials(root, &keys, "completed")?;
        assert_eq!(published.len(), names.len());
        for (row, name) in published.iter().zip(names) {
            assert_eq!(row["task"], name);
            assert_eq!(
                row["steps"][0]["name"].as_str().map(str::len),
                Some(note.len())
            );
        }
        assert_eq!(csv(&published).lines().count(), 3);

        let public = root.join("public");
        fs::remove_file(public.join(TRIAL_INDEX))?;
        let combined = serde_json::to_vec(&published)?;
        assert!(combined.len() as u64 > JSON_LIMIT);
        fs::write(public.join("trials.json"), combined)?;
        let old = public_trials(root, &keys, "completed")?;
        assert_eq!(old.len(), published.len());
        assert_eq!(
            old[1]["steps"][0]["name"].as_str().map(str::len),
            Some(note.len())
        );
        Ok(())
    }
}
