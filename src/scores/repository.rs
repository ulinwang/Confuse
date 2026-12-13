use crate::model::{iso, now_ns};
use crate::store::{Store, decode};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

impl Store {
    pub fn put_score(&self, project: &str, data: Value) -> Result<Value> {
        self.access(|conn| Self::put_score_on(conn, project, data))
    }

    /// Keep validation and the persisted shape identical for transactional score batches.
    pub(crate) fn put_score_on(conn: &Connection, project: &str, mut data: Value) -> Result<Value> {
        data.get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .context("score requires name")?;
        let value = data
            .get("value")
            .filter(|value| value.is_number() || value.is_string() || value.is_boolean())
            .context("score requires a score value")?
            .clone();
        let id = data
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let kind = data
            .get("dataType")
            .and_then(Value::as_str)
            .unwrap_or(if value.is_number() {
                "NUMERIC"
            } else if value.is_boolean() {
                "BOOLEAN"
            } else {
                "CATEGORICAL"
            })
            .to_owned();
        let now = now_ns();
        data["id"] = json!(id);
        data["dataType"] = json!(kind);
        data["source"] = json!(data.get("source").and_then(Value::as_str).unwrap_or("API"));
        data["timestamp"] = json!(iso(now));
        data["createdAt"] = json!(iso(now));
        data["updatedAt"] = json!(iso(now));
        if (kind == "CATEGORICAL" || kind == "TEXT") && data["stringValue"].is_null() {
            data["stringValue"] = value;
        }
        Self::write_score(conn, project, &data, now)?;
        Ok(data)
    }

    pub(crate) fn write_score(
        conn: &Connection,
        project: &str,
        data: &Value,
        created_ns: i64,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO scores(project,id,trace,name,created_ns,data) VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(project,id) DO UPDATE SET trace=excluded.trace,name=excluded.name,data=excluded.data",
            params![project,data["id"].as_str(),data["traceId"].as_str(),data["name"].as_str(),
                created_ns,serde_json::to_string(data)?],
        )?;
        Ok(())
    }

    pub fn scores(
        &self,
        project: &str,
        trace: Option<&str>,
        name: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Value>, usize)> {
        self.access(|conn| {
            const WHERE: &str = "FROM scores WHERE project=?1 AND (?2 IS NULL OR trace=?2) AND (?3 IS NULL OR name=?3)";
            let count = conn.query_row(&format!("SELECT COUNT(*) {WHERE}"), params![project,trace,name],|r|r.get::<_,i64>(0))?;
            let mut stmt=conn.prepare(&format!("SELECT data {WHERE} ORDER BY created_ns DESC,id LIMIT ?4 OFFSET ?5"))?;
            let data=stmt.query_map(params![project,trace,name,i64::try_from(limit)?,i64::try_from(offset)?],|r|r.get::<_,String>(0))?.map(|r|decode(&r?)).collect::<Result<Vec<_>>>()?;
            Ok((data,usize::try_from(count)?))
        })
    }

    pub fn score(&self, project: &str, id: &str) -> Result<Option<Value>> {
        self.access(|c| Self::score_on(c, project, id))
    }

    pub(crate) fn score_on(conn: &Connection, project: &str, id: &str) -> Result<Option<Value>> {
        let data: Option<String> = conn
            .query_row(
                "SELECT data FROM scores WHERE project=?1 AND id=?2",
                params![project, id],
                |r| r.get(0),
            )
            .optional()?;
        data.map(|data| decode(&data)).transpose()
    }

    pub fn delete_score(&self, project: &str, id: &str) -> Result<bool> {
        self.access(|c| {
            Ok(c.execute(
                "DELETE FROM scores WHERE project=?1 AND id=?2",
                params![project, id],
            )? > 0)
        })
    }
}
