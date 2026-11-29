use super::{dataset_history, fail};
use crate::{
    desktop::required,
    model::{iso, now_ns, parse_time, stable_id},
    store::Store,
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

const FIELDS: &[&str] = &["input", "expectedOutput", "metadata"];
const MEDIA_MAX_BYTES: i64 = 32 * 1024 * 1024;

pub(super) fn request(
    store: &Store,
    project: &str,
    procedure: &str,
    input: &Value,
) -> Result<Value> {
    match procedure {
        "datasets.getItemMediaUploadUrl" => prepare_upload(store, project, input),
        "datasets.markItemMediaUploadComplete" => complete_upload(store, project, input),
        "datasets.itemMediaByItemId" => item_media(store, project, input),
        _ => unreachable!(),
    }
}

fn prepare_upload(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let dataset = required(input, "datasetId")?;
    let item = required(input, "datasetItemId")?;
    if item.is_empty() || item.len() > 128 || !FIELDS.contains(&required(input, "field")?) {
        bail!("Invalid dataset item or attachment field");
    }
    let media_type = required(input, "contentType")?;
    if !matches!(
        media_type,
        "image/jpeg"
            | "image/png"
            | "image/gif"
            | "image/webp"
            | "audio/mpeg"
            | "audio/mp3"
            | "audio/wav"
            | "audio/mp4"
            | "audio/ogg"
            | "audio/webm"
            | "video/mp4"
            | "video/ogg"
            | "video/webm"
            | "application/pdf"
    ) {
        bail!("Unsupported dataset media type");
    }
    let size = input["contentLength"]
        .as_i64()
        .filter(|size| (1..=MEDIA_MAX_BYTES).contains(size))
        .context("Invalid dataset media size")?;
    let hash = required(input, "sha256Hash")?;
    if hash.len() != 44
        || STANDARD
            .decode(hash)
            .ok()
            .is_none_or(|digest| digest.len() != 32)
    {
        bail!("Invalid dataset media checksum");
    }
    let media_id = stable_id(
        &[
            project,
            "dataset-media",
            media_type,
            hash,
            &size.to_string(),
        ],
        16,
    );
    let grant = Uuid::new_v4().to_string();
    let expires = now_ns() + 3_600_000_000_000;
    store.transaction(|tx| {
        let exists = tx.query_row("SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind='datasets' AND id=?2)",
            params![project,dataset],|row|row.get::<_,bool>(0))?;
        if !exists {
            return Err(fail("NOT_FOUND","Dataset not found"));
        }
        tx.execute("INSERT INTO media(project,id,trace,mime,size,digest,grant,expires_ns,bytes)
            VALUES(?1,?2,NULL,?3,?4,?5,?6,?7,NULL)
            ON CONFLICT(project,id) DO UPDATE SET grant=excluded.grant,expires_ns=excluded.expires_ns
            WHERE media.expires_ns<=?8 AND media.bytes IS NULL",
            params![project,media_id,media_type,size,hash,grant,expires,now_ns()])?;
        let (uploaded,grant) = tx.query_row("SELECT bytes IS NOT NULL,grant FROM media WHERE project=?1 AND id=?2",
            params![project,media_id],|row|Ok((row.get::<_,bool>(0)?,row.get::<_,String>(1)?)))?;
        Ok(json!({"mediaId":media_id,"uploadUrl":(!uploaded).then(||format!("confuse-ui://workspace/api/confuse/media-upload/{grant}")),
            "uploadHeaders":{}}))
    })
}

fn complete_upload(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let id = required(input, "mediaId")?;
    if !input["uploadHttpStatus"]
        .as_u64()
        .is_some_and(|status| (200..300).contains(&status))
    {
        bail!("Dataset media upload failed");
    }
    let at = parse_time(&input["uploadedAt"]).context("Media upload time is required")?;
    store.access(|conn| {
        let changed = conn.execute("UPDATE media SET uploaded_at=?3 WHERE project=?1 AND id=?2 AND trace IS NULL AND bytes IS NOT NULL",
            params![project,id,iso(at)])?;
        if changed == 0 {
            return Err(fail("NOT_FOUND","Uploaded dataset media not found"));
        }
        Ok(json!({"success":true}))
    })
}

fn item_media(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let id = required(input, "datasetItemId")?;
    let version = dataset_history::requested(input, "datasetItemValidFrom")?;
    let item = if let Some(version) = version {
        store.access(|conn| {
            let row = conn
                .query_row(
                    "SELECT data FROM dataset_item_history WHERE project=?1 AND item=?2
                AND version_ms=?3 AND deleted=0 LIMIT 1",
                    params![project, id, version],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            row.as_deref()
                .map(crate::store::decode::<Value>)
                .transpose()
        })?
    } else {
        store
            .resource(project, "dataset-items", id)?
            .filter(|row| row["id"] == id)
    };
    Ok(json!(
        item.as_ref()
            .map(|row| resolve(store, project, row))
            .transpose()?
            .unwrap_or_default()
    ))
}

fn markers(value: &Value, ids: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            for suffix in text.split("@@@langfuseMedia:").skip(1) {
                if let Some((prefix, _)) = suffix.split_once("@@@")
                    && let Some(id) = prefix.split('|').find_map(|tag| tag.strip_prefix("id="))
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
                {
                    ids.insert(id.to_owned());
                }
            }
        }
        Value::Array(values) => values.iter().for_each(|value| markers(value, ids)),
        Value::Object(fields) => fields.values().for_each(|value| markers(value, ids)),
        _ => {}
    }
}

pub(crate) fn check_references(tx: &Transaction<'_>, project: &str, row: &Value) -> Result<()> {
    let mut ids = BTreeSet::new();
    for field in FIELDS {
        markers(&row[*field], &mut ids);
    }
    if ids.len() > 500 {
        bail!("Too many dataset media references");
    }
    let mut query = tx.prepare(
        "SELECT EXISTS(SELECT 1 FROM media WHERE project=?1 AND id=?2 AND bytes IS NOT NULL)",
    )?;
    for id in ids {
        if !query.query_row(params![project, id], |row| row.get::<_, bool>(0))? {
            bail!("Referenced media is unavailable in this project");
        }
    }
    Ok(())
}

pub(super) fn resolve(store: &Store, project: &str, item: &Value) -> Result<Vec<Value>> {
    let mut references = Vec::new();
    for field in FIELDS {
        let mut ids = BTreeSet::new();
        markers(&item[*field], &mut ids);
        references.extend(ids.into_iter().map(|id| (field, id)));
    }
    if references.is_empty() {
        return Ok(Vec::new());
    }
    store.transaction(|tx| {
        let now = now_ns();
        let expires = now + 3_600_000_000_000;
        tx.execute("DELETE FROM media_read_grants WHERE expires_ns<=?1",[now])?;
        let mut query = tx.prepare("SELECT mime,size FROM media WHERE project=?1 AND id=?2 AND bytes IS NOT NULL")?;
        let mut result = Vec::new();
        for (field,id) in references.into_iter().take(500) {
            if let Some((mime,size)) = query.query_row(params![project,id],
                |row|Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?))).optional()? {
                let grant = Uuid::new_v4().to_string();
                tx.execute("INSERT INTO media_read_grants(grant,project,media_id,expires_ns) VALUES(?1,?2,?3,?4)",
                    params![grant,project,id,expires])?;
                result.push(json!({"mediaId":id,"contentType":mime,"contentLength":size,"field":field,
                    "url":format!("confuse-ui://workspace/api/confuse/media/{grant}"),"urlExpiry":iso(expires)}));
            }
        }
        Ok(result)
    })
}
