use crate::{datasets::history as dataset_history, media::signed_media, shared::fail};
use crate::{
    model::{iso, now_ns, parse_time, stable_id},
    shared::required,
    store::Store,
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const FIELDS: &[&str] = &["expectedOutput", "input", "metadata"];
const MEDIA_MAX_BYTES: i64 = 32 * 1024 * 1024;

pub(crate) fn request(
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

struct MediaReference<'a> {
    id: &'a str,
    field: &'static str,
    path: String,
    marker: &'a str,
}

fn reference_id(text: &str) -> Option<&str> {
    let marker = text
        .strip_prefix("@@@langfuseMedia:")?
        .strip_suffix("@@@")?;
    let mut id = "";
    let mut media_type = false;
    let mut source = false;
    for part in marker.split('|').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=')?;
        match key.trim() {
            "id" => id = value.trim(),
            "type" => media_type = !value.trim().is_empty(),
            "source" => source = !value.trim().is_empty(),
            _ => {}
        }
    }
    (media_type
        && source
        && !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)))
    .then_some(id)
}

fn collect_references<'a>(
    value: &'a Value,
    field: &'static str,
    path: &mut String,
    results: &mut Vec<MediaReference<'a>>,
) -> Result<()> {
    match value {
        Value::String(text) if let Some(id) = reference_id(text) => {
            if results.len() == 500 {
                bail!("Too many dataset media references");
            }
            results.push(MediaReference {
                id,
                field,
                path: path.clone(),
                marker: text,
            });
        }
        Value::Array(values) => {
            let len = path.len();
            for (index, value) in values.iter().enumerate() {
                use std::fmt::Write;
                write!(path, "[{index}]")?;
                collect_references(value, field, path, results)?;
                path.truncate(len);
            }
        }
        Value::Object(fields) => {
            let len = path.len();
            for (key, value) in fields {
                use std::fmt::Write;
                write!(
                    path,
                    "['{}']",
                    key.replace('\\', "\\\\").replace('\'', "\\'")
                )?;
                collect_references(value, field, path, results)?;
                path.truncate(len);
            }
        }
        _ => {}
    }
    Ok(())
}

fn references(row: &Value) -> Result<Vec<MediaReference<'_>>> {
    let mut references = Vec::new();
    let mut path = "$".to_owned();
    for &field in FIELDS {
        collect_references(&row[field], field, &mut path, &mut references)?;
    }
    Ok(references)
}

pub(crate) fn check_references(tx: &Transaction<'_>, project: &str, row: &Value) -> Result<()> {
    let ids: BTreeSet<_> = references(row)?
        .into_iter()
        .map(|reference| reference.id)
        .collect();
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

pub(crate) fn resolve(store: &Store, project: &str, item: &Value) -> Result<Vec<Value>> {
    let references = references(item)?;
    if references.is_empty() {
        return Ok(Vec::new());
    }
    store.transaction(|tx| {
        let now = now_ns();
        tx.execute("DELETE FROM media_read_grants WHERE expires_ns<=?1", [now])?;
        let mut query = tx.prepare(
            "SELECT mime,size FROM media WHERE project=?1 AND id=?2 AND bytes IS NOT NULL",
        )?;
        let mut resolved = BTreeMap::new();
        let mut result = Vec::new();
        for reference in references {
            use std::collections::btree_map::Entry;
            let media = match resolved.entry(reference.id) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let item = query
                        .query_row(params![project, reference.id], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                        })
                        .optional()?;
                    entry.insert(
                        item.map(|(mime, size)| {
                            signed_media(tx, project, reference.id, &mime, size, now)
                        })
                        .transpose()?,
                    )
                }
            };
            if let Some(media) = media {
                result.push(json!({"field":reference.field,"jsonPath":reference.path,
                    "referenceString":reference.marker,"media":media}));
            }
        }
        Ok(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DEFAULT_PROJECT;

    #[test]
    fn saved_media_references_keep_their_field_and_path() {
        let store = Store::memory().unwrap();
        store
            .access(|conn| {
                conn.execute(
                    "INSERT INTO media(project,id,mime,size,digest,grant,expires_ns,bytes)
                 VALUES(?1,'image','image/png',1,'digest','pending',0,X'00')",
                    [DEFAULT_PROJECT],
                )?;
                Ok(())
            })
            .unwrap();
        let marker = "@@@langfuseMedia:type=image/png|id=image|source=bytes@@@";
        let references = resolve(
            &store,
            DEFAULT_PROJECT,
            &json!({
                "input":{"images":[marker, format!("Text with {marker}")]},
                "expectedOutput":marker,
            }),
        )
        .unwrap();
        assert_eq!(references.len(), 2);
        assert_eq!(references[0]["field"], "expectedOutput");
        assert_eq!(references[0]["jsonPath"], "$");
        assert_eq!(references[1]["field"], "input");
        assert_eq!(references[1]["jsonPath"], "$['images'][0]");
        assert_eq!(references[1]["referenceString"], marker);
        assert_eq!(references[1]["media"]["mediaId"], "image");
        assert_eq!(references[0]["media"], references[1]["media"]);
    }
}
