use super::profiles::Secrets;
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{ErrorKind, Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

const JSON_LIMIT: u64 = 4 * 1024 * 1024;
const LOG_LIMIT: u64 = 180_000;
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
    sanitized(
        json!({
            "n_total_trials":value["n_total_trials"],
            "started_at":value["started_at"],
            "finished_at":value["finished_at"],
            "stats":{
                "n_completed_trials":stats["n_completed_trials"], "n_errored_trials":stats["n_errored_trials"],
                "n_running_trials":stats["n_running_trials"], "n_pending_trials":stats["n_pending_trials"],
                "n_cancelled_trials":stats["n_cancelled_trials"], "n_input_tokens":stats["n_input_tokens"],
                "n_output_tokens":stats["n_output_tokens"], "n_cache_tokens":stats["n_cache_tokens"],
                "cost_usd":stats["cost_usd"],
            },
        }),
        keys,
    )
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

pub(super) fn trial_result(root: &Path, trial: &str, keys: &Secrets) -> Result<Value> {
    if !valid_trial(trial) {
        bail!("Invalid trial identifier")
    }
    let path = result_source(root);
    let directory = path.join(trial);
    if !fs::symlink_metadata(&directory).is_ok_and(|info| info.is_dir()) {
        bail!("Trial not found");
    }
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
    let steps: Vec<_> = item["step_results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| {
            json!({
                "name":step["step_name"], "rewards":step["verifier_result"]["rewards"],
                "error":step["exception_info"]["exception_type"],
            })
        })
        .collect();
    let status = if item["exception_info"].is_object()
        || steps.iter().any(|step| step["error"].is_string())
    {
        "failed"
    } else if item["finished_at"].is_string() {
        "completed"
    } else {
        "running"
    };
    let info = json!({
        "id":trial, "task":task, "status":status, "startedAt":item["started_at"], "finishedAt":item["finished_at"],
        "timing":{"environment":item["environment_setup"], "setup":item["agent_setup"],
            "agent":item["agent_execution"], "verifier":item["verifier"]},
        "rewards":item["verifier_result"]["rewards"], "steps":steps, "agentVersion":item["agent_info"]["version"],
        "usage":{"input":agent["n_input_tokens"],"output":agent["n_output_tokens"],
            "cache":agent["n_cache_tokens"], "cost":agent["cost_usd"]},
        "error":item["exception_info"]["exception_message"].as_str().map(|message| message.chars().take(2_000).collect::<String>()),
    });
    Ok(sanitized(info, keys))
}

pub(super) fn trials(root: &Path, keys: &Secrets) -> Vec<Value> {
    let mut entries = fs::read_dir(result_source(root))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|id| trial_result(root, &id, keys).ok())
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    entries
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
            entries.push(json!({"file":relative.to_string_lossy(),"text":value}));
        }
    }
    Ok(json!({"available":!entries.is_empty(),"entries":entries}))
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

pub(super) fn has_receipts(root: &Path) -> Result<bool> {
    let job = root.join("job");
    match fs::symlink_metadata(&job) {
        Ok(info) if !info.is_dir() => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        result => {
            result?;
        }
    }
    for trial in fs::read_dir(job)? {
        let trial = trial?;
        if trial.file_type()?.is_dir() {
            for entry in fs::read_dir(trial.path())? {
                let entry = entry?;
                if receipt_name(&entry.file_name()) && entry.file_type()?.is_file() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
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
    if !has_receipts(root)? {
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

pub(super) fn seal(root: &Path, keys: Option<&Secrets>) -> Result<()> {
    if !archive_prepared(root) {
        let public = root.join("public");
        remove_output(&public)?;
        fs::create_dir(&public)?;
        if let Some(keys) = keys {
            write_archive(root, &public, keys)?;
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

fn write_archive(root: &Path, public: &Path, keys: &Secrets) -> Result<()> {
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
    let mut list = Vec::new();
    for row in trials(root, keys) {
        let trial = row["id"]
            .as_str()
            .filter(|id| valid_trial(id))
            .context("Invalid trial result")?;
        let destination = public.join(trial);
        fs::create_dir_all(&destination)?;
        for (kind, _) in ARTIFACTS {
            fs::write(
                destination.join(format!("{kind}.json")),
                serde_json::to_vec(&artifact(root, Some(trial), kind, keys)?)?,
            )?;
        }
        list.push(row);
    }
    fs::write(public.join("trials.json"), serde_json::to_vec(&list)?)?;
    Ok(())
}

pub(super) fn public_trials(root: &Path, keys: &Secrets) -> Vec<Value> {
    if root.join("sealed").is_file() {
        return raw_json(&root.join("public"), Path::new("trials.json"))
            .ok()
            .and_then(|result| result.as_array().cloned())
            .unwrap_or_default();
    }
    trials(root, keys)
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
    fn artifact_reads_do_not_follow_links_and_exports_mask_credentials() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let outside = tempfile::NamedTempFile::new()?;
        fs::create_dir(temp.path().join("job"))?;
        fs::create_dir(temp.path().join("job/trial"))?;
        std::os::unix::fs::symlink(outside.path(), temp.path().join("job/trial/trial.log"))?;
        assert_eq!(
            artifact(temp.path(), Some("trial"), "trial", &Secrets::new())?["available"],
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
        let trial = root.join("job/trial");
        let keys = Secrets::from([("CONFUSE_MODEL_KEY".into(), "fixture-secret".into())]);
        fs::create_dir_all(trial.join("agent"))?;
        fs::create_dir_all(trial.join("verifier"))?;
        fs::write(root.join("runner.log"), "runner fixture-secret")?;
        fs::write(trial.join("agent/agent.log"), "agent fixture-secret")?;
        fs::write(trial.join("verifier/stdout.txt"), "verifier fixture-secret")?;
        fs::write(trial.join("agent/binary-output"), b"\0fixture-secret")?;
        fs::write(
            trial.join("result.json"),
            r#"{"task_name":"test","exception_info":{"exception_message":"fixture-secret"}}"#,
        )?;
        fs::write(trial.join(".confuse-arbitrary.json"), "fixture-secret")?;
        let receipt = trial.join(".confuse-sandbox.json");
        fs::write(
            &receipt,
            r#"{"id":"sandbox-1","profile":{"provider":"aliyun"}}"#,
        )?;
        let outside = tempfile::NamedTempFile::new()?;
        std::os::unix::fs::symlink(outside.path(), trial.join("untrusted-link"))?;

        seal(root, Some(&keys))?;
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
        assert_eq!(
            artifact(root, None, "run", &no_keys)?["text"],
            "runner [REDACTED]"
        );
        assert_eq!(
            artifact(root, Some("trial"), "agent", &no_keys)?["entries"][0]["text"],
            "agent [REDACTED]"
        );
        assert_eq!(
            artifact(root, Some("trial"), "verifier", &no_keys)?["entries"][0]["text"],
            "verifier [REDACTED]"
        );
        assert_eq!(public_trials(root, &no_keys)[0]["error"], "[REDACTED]");

        fs::remove_file(receipt)?;
        seal(root, None)?;
        assert!(!root.join("job").exists());
        assert_eq!(public_trials(root, &no_keys)[0]["error"], "[REDACTED]");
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
        )?;
        fs::write(root.join(".archive-ready"), [])?;

        seal(root, None)?;
        assert!(!root.join("runner.log").exists());
        assert!(!root.join("public/.output-discarded").exists());
        assert_eq!(
            artifact(root, None, "run", &Secrets::new())?["text"],
            "[REDACTED]"
        );
        Ok(())
    }
}
