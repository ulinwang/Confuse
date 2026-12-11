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
    crate::harbor::ensure_project_deletable(store, project)?;
    batch_exports::remove_project_files(store, project)?;
    let retired_accounts = store.transaction(|tx| {
        let retired_accounts = Store::retire_project_provider_keys(tx, project)?;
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
        crate::harbor::schedule_project_cleanup(tx, project)?;
        if tx.execute("DELETE FROM projects WHERE id=?1", params![project])? == 0 {
            return Err(fail("NOT_FOUND", "Project not found"));
        }
        Ok(retired_accounts)
    })?;
    store.recap_changed().notify_waiters();
    store.discard_retired_provider_keys(&retired_accounts);
    crate::harbor::start_project_cleanup(store.clone(), Some(project.to_owned()));
    Ok(json!(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

    #[tokio::test]
    async fn failed_project_deletion_keeps_harbor_results_and_credentials() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path().join("confuse.sqlite"))?;
        let project = store.create_project("Harbor deletion")?.id;
        let folder = data.path().join("Harbor").join(&project);
        let archive = folder.join("runs/fixture/public");
        fs::create_dir_all(&archive)?;
        fs::write(archive.join("runner.log"), "archived result")?;
        store.access(|conn| {
            conn.execute(
                "INSERT INTO harbor_profiles(project,provider,region,template,generation)
                 VALUES(?1,'e2b','','','fixture')",
                [&project],
            )?;
            Ok(())
        })?;
        let export = store.put_resource(&project, "batch-exports", json!({"format":"CSV"}))?;
        let blocked_export = data
            .path()
            .join("BatchExports")
            .join(format!("{}.csv", export["id"].as_str().unwrap()));
        // The export path is a directory, so removing it as a file fails.
        fs::create_dir_all(&blocked_export)?;

        let assert_preserved = || -> Result<()> {
            assert!(store.has_project(&project)?);
            assert_eq!(
                fs::read_to_string(archive.join("runner.log"))?,
                "archived result"
            );
            store.access(|conn| {
                let queued: u32 = conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM harbor_project_cleanup)
                          + (SELECT COUNT(*) FROM harbor_keychain_cleanup)",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(queued, 0);
                let generation: String = conn.query_row(
                    "SELECT generation FROM harbor_profiles WHERE project=?1",
                    [&project],
                    |row| row.get(0),
                )?;
                assert_eq!(generation, "fixture");
                Ok(())
            })
        };
        assert!(delete(&store, &project).await.is_err());
        assert_preserved()?;

        fs::remove_dir(blocked_export)?;
        store.access(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_delete BEFORE DELETE ON projects
                 BEGIN SELECT RAISE(ABORT, 'fixture deletion failed'); END;",
            )?;
            Ok(())
        })?;
        assert!(delete(&store, &project).await.is_err());
        assert_preserved()?;

        store.access(|conn| Ok(conn.execute_batch("DROP TRIGGER reject_delete")?))?;
        assert_eq!(delete(&store, &project).await?, true);
        assert!(!store.has_project(&project)?);
        tokio::time::timeout(Duration::from_secs(5), async {
            while folder.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        Ok(())
    }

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
