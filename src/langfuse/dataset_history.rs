use crate::{
    model::{iso, parse_time},
    store::{Store, decode},
};
use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

const NS_PER_MS: i64 = 1_000_000;

pub(crate) fn requested(input: &Value, field: &str) -> Result<Option<i64>> {
    let value = &input[field];
    if value.is_null() {
        return Ok(None);
    }
    parse_time(value)
        .map(|ns| Some(ns.div_euclid(NS_PER_MS)))
        .context("Invalid dataset version timestamp")
}

pub(crate) fn latest(store: &Store, project: &str, dataset: &str) -> Result<Option<i64>> {
    store.access(|conn| {
        Ok(conn.query_row(
            "SELECT MAX(version_ms) FROM dataset_item_history WHERE project=?1 AND dataset=?2",
            params![project, dataset],
            |row| row.get::<_, Option<i64>>(0),
        )?)
    })
}

pub(crate) fn timestamp(milliseconds: i64) -> String {
    iso(milliseconds.saturating_mul(NS_PER_MS))
}

pub(super) fn list(
    store: &Store,
    project: &str,
    dataset: &str,
    item: Option<&str>,
) -> Result<Value> {
    store.access(|conn| {
        let mut query = conn.prepare(
            "SELECT DISTINCT version_ms FROM dataset_item_history
            WHERE project=?1 AND dataset=?2 AND (?3 IS NULL OR item=?3) ORDER BY version_ms DESC",
        )?;
        let dates = query
            .query_map(params![project, dataset, item], |row| row.get::<_, i64>(0))?
            .map(|row| row.map(timestamp))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!(dates))
    })
}

pub(super) fn changes(store: &Store, project: &str, dataset: &str, after: i64) -> Result<Value> {
    store.access(|conn| {
        let counts = conn.query_row(
            "SELECT COUNT(*) FILTER (WHERE deleted=0), COUNT(*) FILTER (WHERE deleted=1)
            FROM dataset_item_history WHERE project=?1 AND dataset=?2 AND version_ms>?3",
            params![project, dataset, after],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        Ok(json!({"upserts":counts.0,"deletes":counts.1}))
    })
}

pub(super) fn item_at(
    store: &Store,
    project: &str,
    dataset: &str,
    item: &str,
    at: i64,
) -> Result<Option<Value>> {
    store.access(|conn| {
        let row: Option<(String,i64,bool)> = conn.query_row("SELECT data,version_ms,deleted FROM dataset_item_history
            WHERE project=?1 AND dataset=?2 AND item=?3 AND version_ms<=?4 ORDER BY version_ms DESC LIMIT 1",
            params![project,dataset,item,at],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        row.filter(|(_,_,deleted)|!*deleted).map(|(data,version,_)|wire(&data,version)).transpose()
    })
}

pub(crate) fn items_at(
    store: &Store,
    project: &str,
    dataset: &str,
    at: Option<i64>,
) -> Result<Vec<Value>> {
    let Some(at) = at else {
        return Ok(store
            .resources(project, "dataset-items")?
            .into_iter()
            .filter(|row| row["datasetId"] == dataset)
            .collect());
    };
    store.access(|conn| {
        let mut query = conn.prepare("SELECT current.data,current.version_ms FROM dataset_item_history current
            JOIN (
                SELECT item,MAX(version_ms) version_ms FROM dataset_item_history
                WHERE project=?1 AND dataset=?2 AND version_ms<=?3 GROUP BY item
            ) visible ON visible.item=current.item AND visible.version_ms=current.version_ms
            WHERE current.project=?1 AND current.dataset=?2 AND current.deleted=0 ORDER BY current.version_ms DESC,current.item")?;
        query.query_map(params![project,dataset,at],|row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?)))?
            .map(|row| {let (data,version)=row?; wire(&data,version)}).collect::<Result<_>>()
    })
}

fn wire(data: &str, version: i64) -> Result<Value> {
    let mut item: Value = decode(data)?;
    item["validFrom"] = json!(timestamp(version));
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::DEFAULT_PROJECT;

    #[test]
    fn migrated_items_keep_their_baseline_and_later_versions_across_edits_and_deletion() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("legacy.sqlite");
        let store = Store::open(&path).unwrap();
        let project = DEFAULT_PROJECT;
        let dataset = store
            .put_resource(project, "datasets", json!({"name":"Migration"}))
            .unwrap();
        let dataset = dataset["id"].as_str().unwrap();
        let item = store
            .put_resource(
                project,
                "dataset-items",
                json!({"datasetId":dataset,"input":"Before"}),
            )
            .unwrap();
        let id = item["id"].as_str().unwrap();
        drop(store);
        let old_db = rusqlite::Connection::open(&path).unwrap();
        old_db
            .execute_batch(
                "DROP TRIGGER dataset_item_created_history;
            DROP TRIGGER dataset_item_updated_history; DROP TRIGGER dataset_item_deleted_history;
            DROP TRIGGER dataset_drop_history; DROP TABLE dataset_item_history;",
            )
            .unwrap();
        drop(old_db);

        let store = Store::open(&path).unwrap();
        let baseline = latest(&store, project, dataset).unwrap().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(3));
        store
            .put_resource(
                project,
                "dataset-items",
                json!({"id":id,"datasetId":dataset,"input":"After"}),
            )
            .unwrap();
        let edited = latest(&store, project, dataset).unwrap().unwrap();
        assert!(edited > baseline);
        assert_eq!(
            item_at(&store, project, dataset, id, baseline)
                .unwrap()
                .unwrap()["input"],
            "Before"
        );
        assert_eq!(
            items_at(&store, project, dataset, Some(edited)).unwrap()[0]["input"],
            "After"
        );
        std::thread::sleep(std::time::Duration::from_millis(3));
        store.delete_resource(project, "dataset-items", id).unwrap();
        let latest = latest(&store, project, dataset).unwrap().unwrap();
        assert!(
            item_at(&store, project, dataset, id, latest)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            list(&store, project, dataset, Some(id))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            changes(&store, project, dataset, baseline).unwrap(),
            json!({"upserts":1,"deletes":1})
        );

        let other = store.create_project("Separate").unwrap();
        assert!(
            items_at(&store, &other.id, dataset, Some(edited))
                .unwrap()
                .is_empty()
        );
    }
}
