//! Generic workspace and SDK CRUD predates versioned evaluation. It may
//! manage legacy trace rules, but cannot inject or overwrite managed jobs.
use crate::{
    shared::fail,
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::params;
use serde_json::Value;

pub(crate) fn managed(kind: &str) -> bool {
    matches!(
        kind,
        "evaluators"
            | "evaluator-versions"
            | "evaluation-rules"
            | "evaluation-backfills"
            | "evaluation-runs"
    )
}

fn legacy(kind: &str, row: &Value) -> bool {
    match kind {
        "evaluators" => {
            row["type"] != "PLUGIN"
                && row.get("latestVersion").is_none()
                && row.get("definition").is_none()
                && row.get("plugin").is_none()
        }
        "evaluation-rules" => row.get("assignments").is_none(),
        _ => false,
    }
}

fn denied() -> anyhow::Error {
    fail(
        "FORBIDDEN",
        "Manage versioned evaluations through the Evaluators workspace",
    )
}

pub(crate) fn save(store: &Store, project: &str, kind: &str, data: Value) -> Result<Value> {
    if !managed(kind) {
        return store.put_resource(project, kind, data);
    }
    store.transaction(|tx| {
        // Validate the merged row in the same transaction to cover patches
        // that do not include the discriminator or target a pre-existing ID.
        let saved = Store::write_resource(tx, project, kind, data)?;
        if !legacy(kind, &saved) {
            return Err(denied());
        }
        Ok(saved)
    })
}

pub(crate) fn remove(store: &Store, project: &str, kind: &str, id: &str) -> Result<bool> {
    if !managed(kind) {
        return store.delete_resource(project, kind, id);
    }
    store.transaction(|tx| {
        let mut stmt = tx.prepare(
            "SELECT data FROM resources WHERE project=?1 AND kind=?2 AND (id=?3 OR name=?3)",
        )?;
        for row in stmt.query_map(params![project, kind, id], |r| r.get::<_, String>(0))? {
            if !legacy(kind, &decode(&row?)?) {
                return Err(denied());
            }
        }
        Ok(tx.execute(
            "DELETE FROM resources WHERE project=?1 AND kind=?2 AND (id=?3 OR name=?3)",
            params![project, kind, id],
        )? > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn generic_writes_cannot_change_registered_evaluators_or_claims() -> Result<()> {
        let store = Store::memory()?;
        let project = "local";
        let row =
            json!({"id":"existing","type":"PLUGIN","latestVersion":{"version":1},"name":"Rule"});
        store.put_resource(project, "evaluators", row.clone())?;
        assert!(
            save(
                &store,
                project,
                "evaluators",
                json!({"id":"existing","type":"code"})
            )
            .is_err()
        );
        assert!(
            save(
                &store,
                project,
                "evaluation-rules",
                json!({"assignments":[{"evaluatorId":"existing"}]})
            )
            .is_err()
        );
        assert!(save(&store, project, "evaluation-runs", json!({"success":true})).is_err());
        assert!(
            save(
                &store,
                project,
                "evaluation-backfills",
                json!({"status":"QUEUED"})
            )
            .is_err()
        );
        assert!(remove(&store, project, "evaluators", "Rule").is_err());
        assert_eq!(
            store.resource(project, "evaluators", "existing")?.unwrap()["type"],
            "PLUGIN"
        );
        let old = save(
            &store,
            project,
            "evaluators",
            json!({"name":"Legacy","type":"code","code":"() => ({value:1})"}),
        )?;
        assert!(remove(
            &store,
            project,
            "evaluators",
            old["id"].as_str().unwrap()
        )?);
        Ok(())
    }
}
