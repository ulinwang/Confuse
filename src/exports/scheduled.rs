use crate::{
    model::{TraceFilter, iso, now_ns, parse_time},
    resources::matches_filters,
    shared::required,
    store::Store,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::PathBuf,
};
use uuid::Uuid;

pub(crate) fn configure_export(store: &Store, project: &str, mut data: Value) -> Result<Value> {
    let directory = PathBuf::from(required(&data, "directory")?);
    if !directory.is_absolute() || !directory.is_dir() {
        bail!("Choose an export directory");
    }
    let frequency = data["intervalMinutes"].as_u64().unwrap_or(60);
    if !(1..=43200).contains(&frequency) {
        bail!("Choose an interval from 1 to 43200 minutes");
    }
    data["nextRunNs"] = json!(now_ns() + i64::try_from(frequency)? * 60_000_000_000);
    data["intervalMinutes"] = json!(frequency);
    store.put_resource(project, "exports", data)
}

pub(crate) fn write_export(store: &Store, project: &str, data: &Value) -> Result<Value> {
    let directory = PathBuf::from(required(data, "directory")?);
    if !directory.is_absolute() || !directory.is_dir() {
        bail!("Choose an export directory");
    }
    let is_csv = data["format"] == "csv";
    let suffix = if is_csv { "csv" } else { "jsonl" };
    let name = format!(
        "Confuse-{}-{}.{suffix}",
        now_ns() / 1_000_000_000,
        Uuid::new_v4().simple()
    );
    let destination = directory.join(name);
    let temporary = destination.with_extension("tmp");
    let result = (|| {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        let mut writer = BufWriter::new(file);
        let filter = TraceFilter {
            from: data.get("fromTimestamp").and_then(parse_time),
            to: data.get("toTimestamp").and_then(parse_time),
            source: data["source"].as_str().filter(|value| !value.is_empty()),
            ..Default::default()
        };
        if is_csv {
            writeln!(writer, "id,name,source,timestamp,sessionId")?;
        }
        let mut offset = 0;
        let mut count = 0;
        loop {
            let (traces, total) = store.traces(project, &filter, 500, offset)?;
            offset += traces.len();
            for trace in traces {
                if !matches_filters(&trace.public(), &data["filters"]) {
                    continue;
                }
                if is_csv {
                    let fields = [
                        trace.id,
                        trace.name,
                        trace.source,
                        iso(trace.start_ns),
                        trace.session_id.unwrap_or_default(),
                    ];
                    let fields = fields
                        .iter()
                        .map(|s| format!("\"{}\"", s.replace('"', "\"\"")))
                        .collect::<Vec<_>>();
                    writeln!(writer, "{}", fields.join(","))?;
                } else {
                    writeln!(writer, "{}", trace.public())?;
                }
                count += 1;
            }
            if offset >= total {
                break;
            }
        }
        writer.flush()?;
        fs::rename(&temporary, &destination)?;
        Ok(json!({"path":destination,"count":count}))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

pub(crate) fn poll(store: &Store, project: &str) -> Result<()> {
    for schedule in store.resources(project, "exports")? {
        let now = now_ns();
        if schedule["nextRunNs"]
            .as_i64()
            .is_some_and(|next| next <= now)
            && schedule["active"] != false
        {
            let output = write_export(store, project, &schedule);
            let period = schedule["intervalMinutes"].as_i64().unwrap_or(60);
            let _ = store.put_resource(project, "exports", json!({
                "id":schedule["id"], "nextRunNs":now+period*60_000_000_000,
                "lastResult":output.as_ref().ok(),"error":output.as_ref().err().map(|error|error.to_string())
            }));
            let _ = store.notify(
                project,
                "Scheduled export",
                if output.is_ok() {
                    "Export completed"
                } else {
                    "Export failed"
                },
                if output.is_ok() { "success" } else { "warning" },
                schedule["id"].as_str(),
                true,
            );
        }
    }
    Ok(())
}
