use super::{
    fail, scores,
    tracing::{event_rows_with_io, includes, paginate, session_rows, sort_rows, trace_rows},
};
use crate::{
    api::Failure,
    desktop::required,
    model::{iso, now_ns, parse_time},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use axum::{
    body::Body,
    http::header,
    response::{IntoResponse, Response},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder, OpenOptions},
    io::{BufWriter, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

const EXPORTS: &str = "batch-exports";
const HOUR: i64 = 3_600_000_000_000;
const DOWNLOAD_TTL: i64 = HOUR / 6;
const ROW_TABLES: &[&str] = &[
    "traces",
    "observations",
    "events",
    "sessions",
    "scores",
    "dataset_items",
    "dataset_run_items",
];

enum Format {
    Csv,
    Json,
    JsonLines,
}

impl Format {
    fn parse(value: &Value) -> Result<Self> {
        match value.as_str() {
            Some("CSV") => Ok(Self::Csv),
            Some("JSON") => Ok(Self::Json),
            Some("JSONL") => Ok(Self::JsonLines),
            _ => bail!("Choose CSV, JSON, or JSONL"),
        }
    }

    fn file_type(&self) -> (&'static str, &'static str) {
        match self {
            Self::Csv => ("csv", "text/csv; charset=utf-8"),
            Self::Json => ("json", "application/json; charset=utf-8"),
            Self::JsonLines => ("jsonl", "application/x-ndjson; charset=utf-8"),
        }
    }
}

fn is_active(row: &Value) -> bool {
    matches!(row["status"].as_str(), Some("QUEUED" | "PROCESSING"))
}

fn get(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let id = required(input, "batchExportId")?;
    store
        .resource(project, EXPORTS, id)?
        .filter(|row| row["id"] == id)
        .ok_or_else(|| fail("NOT_FOUND", "Batch export not found"))
}

pub(super) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    match name {
        "batchExport.all" => {
            let mut rows = store.resources(project, EXPORTS)?;
            let total = rows.len();
            for row in &mut rows {
                let expired =
                    parse_time(&row["expiresAt"]).is_some_and(|expiry| expiry <= now_ns());
                row["isExpired"] = json!(expired);
                row["isDownloadable"] = json!(row["status"] == "COMPLETED" && !expired);
                row["user"] = json!({"id":"confuse-local","name":"Local","image":null});
            }
            Ok(json!({"exports":paginate(rows,input)?,"totalCount":total}))
        }
        "batchExport.create" => {
            let label = required(input, "name")?.trim();
            if label.is_empty() || label.len() > 512 {
                bail!("Enter an export name");
            }
            Format::parse(&input["format"])?;
            let mut query = input["query"].clone();
            let table = required(&query, "tableName")?;
            if !ROW_TABLES.contains(&table) {
                bail!("This table is unavailable for a local export");
            }
            if !query["filter"].is_null() && !query["filter"].is_array() {
                bail!("Invalid export filters");
            }
            query["useEventsTable"] = json!(true);
            store.transaction(|tx| {
                let queued = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2
                    AND json_extract(data,'$.status') IN ('QUEUED','PROCESSING'))",
                    params![project, EXPORTS],
                    |row| row.get::<_, bool>(0),
                )?;
                if queued {
                    return Err(fail(
                        "CONFLICT",
                        "Wait for the active export to finish or cancel it first",
                    ));
                }
                let row = Store::write_resource(
                    tx,
                    project,
                    EXPORTS,
                    json!({"name":label,"status":"QUEUED","format":input["format"],"query":query,
                        "userId":"confuse-local","finishedAt":null,"expiresAt":null,"log":null}),
                )?;
                Ok(json!({"id":row["id"]}))
            })
        }
        "batchExport.cancel" => {
            let row = get(store, project, input)?;
            change_active(
                store,
                project,
                required(&row, "id")?,
                json!({
                    "status":"CANCELLED","finishedAt":iso(now_ns())
                }),
            )?;
            Ok(Value::Null)
        }
        "batchExport.downloadUrl" => {
            let row = get(store, project, input)?;
            let id = required(&row, "id")?;
            let now = now_ns();
            let expiry = parse_time(&row["expiresAt"]).filter(|expiration| *expiration > now);
            if row["status"] != "COMPLETED" || expiry.is_none() {
                bail!("The export is unavailable for download");
            }
            let expiry = expiry.unwrap().min(now + DOWNLOAD_TTL);
            let grant = Uuid::new_v4().to_string();
            store.transaction(|tx| {
                tx.execute("DELETE FROM batch_export_grants WHERE expires_ns<=?1", [now])?;
                tx.execute("INSERT INTO batch_export_grants VALUES(?1,?2,?3,?4)", params![grant,project,id,expiry])?;
                Ok(json!({"url":format!("confuse-ui://workspace/api/confuse/batch-export/{grant}")}))
            })
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn change_active(store: &Store, project: &str, id: &str, mut changes: Value) -> Result<bool> {
    changes["id"] = json!(id);
    store.transaction(|tx| {
        let active = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND id=?3
            AND json_extract(data,'$.status') IN ('QUEUED','PROCESSING'))",
            params![project, EXPORTS, id],
            |row| row.get::<_, bool>(0),
        )?;
        if active {
            Store::write_resource(tx, project, EXPORTS, changes)?;
        }
        Ok(active)
    })
}

fn file_path(store: &Store, id: &str, format: &Format) -> Result<PathBuf> {
    let id = Uuid::parse_str(id).context("Invalid export ID")?;
    let root = store.access(|db| {
        db.path()
            .filter(|path| !path.is_empty())
            .and_then(|path| Path::new(path).parent())
            .map(Path::to_path_buf)
            .context("Local export folder is unavailable")
    })?;
    let (extension, _) = format.file_type();
    Ok(root.join("BatchExports").join(format!("{id}.{extension}")))
}

pub(super) fn remove_project_files(store: &Store, project: &str) -> Result<()> {
    for row in store.resources(project, EXPORTS)? {
        let destination = file_path(
            store,
            required(&row, "id")?,
            &Format::parse(&row["format"])?,
        )?;
        for path in [destination.with_extension("partial"), destination] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

fn record_rows(store: &Store, project: &str, query: &Value) -> Result<Vec<Value>> {
    let mut rows = match required(query, "tableName")? {
        "traces" => trace_rows(store, project, query)?,
        "events" | "observations" => event_rows_with_io(store, project, query, true)?,
        "sessions" => session_rows(store, project, query)?,
        "scores" => scores::list(store, project, query)?,
        table @ ("dataset_items" | "dataset_run_items") => {
            let kind = if table == "dataset_items" {
                "dataset-items"
            } else {
                "experiment-items"
            };
            store
                .resources(project, kind)?
                .into_iter()
                .filter(|row| includes(row, &query["filter"]))
                .collect()
        }
        _ => bail!("Unknown export table"),
    };
    sort_rows(&mut rows, &query["orderBy"]);
    if let Some(limit) = query["limit"].as_u64().filter(|limit| *limit > 0) {
        let page = query["page"].as_u64().unwrap_or(0);
        rows = rows
            .into_iter()
            .skip(page.saturating_mul(limit) as usize)
            .take(limit as usize)
            .collect();
    }
    Ok(rows)
}

fn csv_cell(value: &Value) -> String {
    if value.is_null() {
        return "\"\"".to_owned();
    }
    let text = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    let prefix = value.is_string() && text.trim_start().starts_with(['=', '+', '-', '@']);
    format!(
        "\"{}{}\"",
        if prefix { "'" } else { "" },
        text.replace('"', "\"\"")
    )
}

fn write_file(path: &Path, rows: &[Value], format: &Format) -> Result<()> {
    let temporary = path.with_extension("partial");
    let mut dir = DirBuilder::new();
    dir.recursive(true).mode(0o700);
    dir.create(path.parent().context("Export folder is unavailable")?)?;
    // A partial file can remain after an interrupted export. It is never downloadable.
    if temporary.exists() {
        fs::remove_file(&temporary)?;
    }
    let result = (|| {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        let mut writer = BufWriter::new(file);
        match format {
            Format::Json => serde_json::to_writer(&mut writer, rows)?,
            Format::JsonLines => {
                for row in rows {
                    serde_json::to_writer(&mut writer, row)?;
                    writer.write_all(b"\n")?;
                }
            }
            Format::Csv => {
                let keys = rows
                    .iter()
                    .filter_map(Value::as_object)
                    .flat_map(|row| row.keys())
                    .collect::<BTreeSet<_>>();
                if !keys.is_empty() {
                    let header = keys
                        .iter()
                        .map(|key| csv_cell(&json!(key)))
                        .collect::<Vec<_>>()
                        .join(",");
                    writeln!(writer, "{header}")?;
                    for row in rows {
                        let line = keys
                            .iter()
                            .map(|key| csv_cell(&row[key.as_str()]))
                            .collect::<Vec<_>>()
                            .join(",");
                        writeln!(writer, "{line}")?;
                    }
                }
            }
        };
        writer.flush()?;
        writer.get_ref().sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn run_export(store: &Store, project: &str, row: &Value) -> Result<()> {
    let id = required(row, "id")?;
    let format = Format::parse(&row["format"])?;
    let path = file_path(store, id, &format)?;
    if !change_active(store, project, id, json!({"status":"PROCESSING"}))? {
        return Ok(());
    }
    let rows = record_rows(store, project, &row["query"])?;
    write_file(&path, &rows, &format)?;
    let now = now_ns();
    if change_active(
        store,
        project,
        id,
        json!({
            "status":"COMPLETED","finishedAt":iso(now),"expiresAt":iso(now + 24 * HOUR),"rowCount":rows.len(),
        }),
    )? {
        store.notify(
            project,
            "Export ready",
            required(row, "name")?,
            "success",
            None,
            true,
        )?;
    } else {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

fn tick(store: &Store) -> Result<()> {
    for project in store.projects()? {
        let _ = super::dataset_batch::process_pending(store, &project.id);
        for row in store.resources(&project.id, EXPORTS)? {
            let id = required(&row, "id")?;
            if is_active(&row) {
                if let Err(error) = run_export(store, &project.id, &row)
                    && change_active(
                        store,
                        &project.id,
                        id,
                        json!({
                            "status":"FAILED","finishedAt":iso(now_ns()),"log":error.to_string(),
                        }),
                    )?
                {
                    store.notify(
                        &project.id,
                        "Export failed",
                        required(&row, "name")?,
                        "warning",
                        None,
                        true,
                    )?;
                }
            } else if row["status"] == "COMPLETED"
                && row["fileRemoved"] != true
                && parse_time(&row["expiresAt"]).is_some_and(|expiry| expiry <= now_ns())
            {
                let path = file_path(store, id, &Format::parse(&row["format"])?)?;
                match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                store.put_resource(&project.id, EXPORTS, json!({"id":id,"fileRemoved":true}))?;
            }
        }
    }
    Ok(())
}

pub(crate) async fn worker(store: Store) {
    let mut timer = tokio::time::interval(Duration::from_secs(3));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let store = store.clone();
        let _ = tokio::task::spawn_blocking(move || tick(&store)).await;
    }
}

pub(crate) async fn download(store: &Store, grant: &str) -> Result<Response, Failure> {
    Uuid::parse_str(grant).map_err(|_| Failure::missing())?;
    let result = store
        .access(|db| {
            Ok(db
                .query_row(
                    "SELECT r.id,r.data FROM batch_export_grants g JOIN resources r
             ON r.project=g.project AND r.id=g.export AND r.kind='batch-exports'
             WHERE g.grant=?1 AND g.expires_ns>?2 AND json_extract(r.data,'$.status')='COMPLETED'",
                    params![grant, now_ns()],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?)
        })?
        .ok_or_else(Failure::missing)?;
    let row: Value = decode(&result.1)?;
    let format = Format::parse(&row["format"])?;
    let (ext, mime) = format.file_type();
    let file = tokio::fs::File::open(file_path(store, &result.0, &format)?)
        .await
        .map_err(|_| Failure::missing())?;
    let encoded = percent_encoding::utf8_percent_encode(
        row["name"].as_str().unwrap_or("Confuse"),
        percent_encoding::NON_ALPHANUMERIC,
    );
    let disposition =
        format!("attachment; filename=\"Confuse-export.{ext}\"; filename*=UTF-8''{encoded}.{ext}");
    let stream = futures_util::stream::try_unfold(file, |mut file| async {
        let mut bytes = vec![0; 64 * 1024];
        let n = file.read(&mut bytes).await?;
        bytes.truncate(n);
        Ok::<_, std::io::Error>((n > 0).then_some((bytes, file)))
    });
    Ok((
        [
            (header::CONTENT_TYPE, mime.to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DEFAULT_PROJECT;

    #[tokio::test]
    async fn background_exports_filter_rows_and_require_a_project_scoped_download_grant() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("fixture.sqlite")).unwrap();
        let project = DEFAULT_PROJECT;
        let other = store.create_project("Other").unwrap();
        store
            .put_score(project, json!({"name":"Selected","value":10}))
            .unwrap();
        store
            .put_score(project, json!({"name":"Excluded","value":20}))
            .unwrap();
        store
            .put_score(&other.id, json!({"name":"Selected","value":30}))
            .unwrap();
        let input = json!({"name":"Fixture export","format":"JSONL","query":{
            "tableName":"scores","filter":[{"column":"name","type":"string","operator":"=","value":"Selected"}],
        }});
        let job = request(&store, project, "batchExport.create", &input).unwrap();
        let selected = json!({"batchExportId":job["id"]});
        assert!(request(&store, project, "batchExport.create", &input).is_err());
        assert!(request(&store, project, "batchExport.downloadUrl", &selected).is_err());
        tick(&store).unwrap();
        let exports = request(&store, project, "batchExport.all", &json!({})).unwrap();
        assert_eq!(exports["exports"][0]["status"], "COMPLETED");
        assert_eq!(exports["exports"][0]["rowCount"], 1);
        assert!(request(&store, &other.id, "batchExport.downloadUrl", &selected).is_err());
        let grant = request(&store, project, "batchExport.downloadUrl", &selected).unwrap();
        let grant = grant["url"].as_str().unwrap().rsplit('/').next().unwrap();
        let file = download(&store, grant).await.ok().unwrap();
        let bytes = axum::body::to_bytes(file.into_body(), 32_768)
            .await
            .unwrap();
        let score: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(score["value"], 10);
        store
            .access(|conn| {
                conn.execute(
                    "UPDATE batch_export_grants SET expires_ns=0 WHERE grant=?1",
                    [grant],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(download(&store, grant).await.is_err());
        let cancelled = request(&store, project, "batchExport.create", &input).unwrap();
        request(
            &store,
            project,
            "batchExport.cancel",
            &json!({"batchExportId":cancelled["id"]}),
        )
        .unwrap();
        tick(&store).unwrap();
        assert_eq!(
            store
                .resource(project, EXPORTS, cancelled["id"].as_str().unwrap())
                .unwrap()
                .unwrap()["status"],
            "CANCELLED"
        );
        assert_eq!(store.notifications(project).unwrap().len(), 1);
    }
}
