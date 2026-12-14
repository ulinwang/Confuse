use crate::{
    model::{iso, now_ns},
    shared::{fail, required},
    store::Store,
};
use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};
pub(crate) const MEDIA_TTL_SECONDS: i64 = 3600;

pub(crate) fn signed_media(
    tx: &rusqlite::Transaction<'_>,
    project: &str,
    id: &str,
    mime: &str,
    size: i64,
    now: i64,
) -> Result<Value> {
    let grant = uuid::Uuid::new_v4().to_string();
    let expiry = now + MEDIA_TTL_SECONDS * 1_000_000_000;
    tx.execute(
        "INSERT INTO media_read_grants(grant,project,media_id,expires_ns) VALUES(?1,?2,?3,?4)",
        params![grant, project, id, expiry],
    )?;
    Ok(json!({"mediaId":id,"contentType":mime,"contentLength":size,
        "url":format!("confuse-ui://workspace/api/confuse/media/{grant}"),"urlExpiry":iso(expiry)}))
}

pub(crate) fn media_by_id(store: &Store, project: &str, input: &Value) -> Result<Value> {
    use rusqlite::OptionalExtension;
    let id = required(input, "mediaId")?;
    store.transaction(|tx| {
        let (mime, size) = tx
            .query_row(
                "SELECT mime,size FROM media WHERE project=?1 AND id=?2 AND bytes IS NOT NULL",
                params![project, id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .ok_or_else(|| fail("NOT_FOUND", "Media asset not found"))?;
        let now = now_ns();
        tx.execute("DELETE FROM media_read_grants WHERE expires_ns<=?1", [now])?;
        let mut media = signed_media(tx, project, id, &mime, size, now)?;
        media["urlTtlSeconds"] = json!(MEDIA_TTL_SECONDS);
        Ok(media)
    })
}

pub(crate) fn trace_media(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let trace = required(input, "traceId")?;
    let observation = input["observationId"].as_str().unwrap_or_default();
    let now = now_ns();
    store.transaction(|tx| {
        let mut query = tx.prepare(
            "SELECT m.id,m.mime,m.size,l.field FROM media_trace_links l JOIN media m ON m.project=l.project AND m.id=l.media_id
                WHERE l.project=?1 AND l.trace=?2 AND l.observation=?3 AND m.bytes IS NOT NULL
             UNION ALL
             SELECT m.id,m.mime,m.size,'input' FROM media m WHERE m.project=?1 AND m.trace=?2 AND ?3=''
                AND m.bytes IS NOT NULL AND NOT EXISTS(
                    SELECT 1 FROM media_trace_links l WHERE l.project=m.project AND l.media_id=m.id)
             ORDER BY 1,4 LIMIT 500",
        )?;
        let matches=query.query_map(params![project,trace,observation],|row|
            Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?, row.get::<_,i64>(2)?, row.get::<_,String>(3)?))
        )?.collect::<rusqlite::Result<Vec<_>>>()?;
        tx.execute("DELETE FROM media_read_grants WHERE expires_ns<=?1",[now])?;
        let mut rows=Vec::with_capacity(matches.len());
        for (id,mime,size,field) in matches {
            let mut media = signed_media(tx, project, &id, &mime, size, now)?;
            media["field"] = json!(field);
            rows.push(media);
        }
        Ok(json!(rows))
    })
}
