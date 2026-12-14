//! Shared database startup sequence for new, upgraded and in-memory stores.
use crate::{
    model::now_ns,
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::Result;
use rusqlite::{Connection, params};

pub(crate) fn schema(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(include_str!("store.sql"))?;
    conn.execute_batch(include_str!("agents/store.sql"))?;
    let tx = conn.transaction()?;
    if tx.execute(
        "INSERT OR IGNORE INTO settings(key,value) VALUES('store:observation-relocations',1)",
        [],
    )? != 0
    {
        // CREATE TRIGGER IF NOT EXISTS cannot replace the installed rules.
        tx.execute_batch(
            "DROP TRIGGER IF EXISTS delete_trace_media;
                 DROP TRIGGER IF EXISTS dataset_item_updated_history;",
        )?;
    }
    tx.execute_batch(include_str!("resources.sql"))?;
    tx.commit()?;
    conn.execute_batch(include_str!("topics.sql"))?;
    conn.execute_batch(crate::harbor::SCHEMA)?;
    crate::recap::initialize(conn)?;
    conn.execute(
        "INSERT OR IGNORE INTO projects(id, name, created_ns) VALUES(?1, 'Local', ?2)",
        params![DEFAULT_PROJECT, now_ns()],
    )?;

    conn.execute_batch(crate::plugins::SCHEMA)?;
    Ok(())
}
pub(crate) fn data(store: &Store) -> Result<()> {
    // Older builds retained invalid grants. Discard them before a connection
    // can be edited back to the values that the user originally authorized.
    store.transaction(|tx| crate::plugins::reconcile_grants(tx, None))?;
    crate::agents::codex::migrate_turn_spans(store)?;
    crate::agents::migrate_kimi_tool_ids(store)
}
