use super::{Format, file_path};
use crate::{
    api::Failure,
    model::now_ns,
    store::{Store, decode},
};
use axum::{
    body::Body,
    http::header,
    response::{IntoResponse, Response},
};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use uuid::Uuid;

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
