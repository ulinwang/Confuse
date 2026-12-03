use super::{batch_exports, fail, gateway};
use crate::store::{DEFAULT_PROJECT, Store};
use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};

pub(super) fn deletion_protection(store: &Store, project: &str) -> Result<Value> {
    Ok(json!({
        "isGatewayIngestionProject":gateway::get(store)?["defaultIngestionProjectId"] == project,
        "defaultLocalProject":project == DEFAULT_PROJECT,
    }))
}

pub(super) async fn delete(store: &Store, project: &str) -> Result<Value> {
    if project == DEFAULT_PROJECT {
        return Err(fail(
            "CONFLICT",
            "The default local project holds the workspace configuration",
        ));
    }
    let _guard = store.lock_harbor().await;
    if !store.has_project(project)? {
        return Err(fail("NOT_FOUND", "Project not found"));
    }
    crate::harbor::remove_project(store, project)?;
    batch_exports::remove_project_files(store, project)?;
    store.remove_provider_keys_for(project, &["llm-connections"])?;
    store.transaction(|tx| {
        gateway::clear_ingestion_project(tx, project)?;
        for key in ["topic-settings", "session-view-pins", "home-dashboard"] {
            tx.execute(
                "DELETE FROM settings WHERE key=?1",
                [format!("{key}:{project}")],
            )?;
        }
        for key in ["session-bookmark", "default-view"] {
            let prefix = format!("{key}:{project}:");
            tx.execute(
                "DELETE FROM settings WHERE substr(key,1,length(?1))=?1",
                [prefix],
            )?;
        }
        tx.execute(
            "DELETE FROM settings WHERE key='last-visited-project' AND value=?1",
            [project],
        )?;
        // Delete the dataset roots first so their cascading item deletions do not record tombstones.
        tx.execute(
            "DELETE FROM resources WHERE project=?1 AND kind='datasets'",
            [project],
        )?;
        if tx.execute("DELETE FROM projects WHERE id=?1", params![project])? == 0 {
            return Err(fail("NOT_FOUND", "Project not found"));
        }
        Ok(json!(true))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deleting_a_project_revokes_its_keys_and_clears_its_gateway_configuration() {
        let store = Store::memory().unwrap();
        let project = store.create_project("QA project").unwrap().id;
        let key = store.create_key(&project, "sdk").unwrap();
        let preserved = store.create_key(DEFAULT_PROJECT, "sdk").unwrap();
        let dataset = store
            .put_resource(&project, "datasets", json!({"name":"Disposable"}))
            .unwrap();
        store
            .put_resource(
                &project,
                "dataset-items",
                json!({"datasetId":dataset["id"],"input":"test"}),
            )
            .unwrap();
        gateway::request(
            &store,
            "aiGateway.updateConfig",
            &json!({
                "orgId":"local","ingestionMode":"USAGE","defaultIngestionProjectId":project,
            }),
        )
        .unwrap();
        assert_eq!(
            deletion_protection(&store, &project).unwrap()["isGatewayIngestionProject"],
            true
        );
        assert_eq!(delete(&store, &project).await.unwrap(), true);
        assert!(gateway::get(&store).unwrap().is_null());
        assert!(
            store
                .project_for_key(&key.public_key, &key.secret_key)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .project_for_key(&preserved.public_key, &preserved.secret_key)
                .unwrap()
                .as_deref(),
            Some(DEFAULT_PROJECT)
        );
        assert!(delete(&store, DEFAULT_PROJECT).await.is_err());
        assert_eq!(store.projects().unwrap().len(), 1);
    }
}
