use super::*;
use std::os::unix::fs::PermissionsExt;
use std::task::Poll;

fn fixture(script: &str) -> Result<(tempfile::TempDir, Store, Harbor)> {
    let data = tempfile::tempdir()?;
    let store = Store::open(data.path().join("confuse.sqlite"))?;
    let mut harbor = Harbor::open(
        store.clone(),
        data.path().to_owned(),
        data.path().to_owned(),
    )?;
    let runtime = data.path().join("test-runtime");
    let python = runtime.join("python/bin/python3");
    fs::create_dir_all(python.parent().unwrap())?;
    fs::write(&python, format!("#!/bin/sh\nset -eu\n{script}\n"))?;
    fs::set_permissions(&python, fs::Permissions::from_mode(0o700))?;
    Arc::get_mut(&mut harbor.state).unwrap().runtime = runtime;
    Ok((data, store, harbor))
}

fn deletion(project: &str) -> Value {
    json!({"procedure":"projects.delete","input":{"projectId":project}})
}

fn startup(project: &str, preview: &str) -> Value {
    json!({"project":project,"previewId":preview,"requestId":Uuid::new_v4().to_string(),
        "name":"Race fixture","agent":"oracle","provider":"docker","attempts":1,"concurrency":1})
}

#[tokio::test]
async fn a_start_waiting_for_project_deletion_rechecks_the_project() -> Result<()> {
    let (_data, store, harbor) = fixture("exit 1")?;
    let project = store.create_project("Delete first")?.id;
    let deletion = deletion(&project);
    let request = startup(&project, &Uuid::new_v4().to_string());
    let guard = store.lock_harbor().await;
    let mut delete = std::pin::pin!(crate::langfuse::request(&store, &deletion));
    assert!(matches!(
        futures_util::poll!(delete.as_mut()),
        Poll::Pending
    ));
    let mut start = std::pin::pin!(harbor.handle("harbor.start", &request));
    assert!(matches!(futures_util::poll!(start.as_mut()), Poll::Pending));
    drop(guard);

    assert_eq!(delete.await?["data"], true);
    assert_eq!(start.await.unwrap_err().to_string(), "Project not found");
    assert!(!harbor.project_root(&project)?.exists());
    Ok(())
}

#[tokio::test]
async fn project_deletion_respects_a_start_that_acquired_the_lock_first() -> Result<()> {
    let (_data, store, harbor) = fixture("exec /bin/sleep 60")?;
    let project = store.create_project("Start first")?.id;
    let preview = Uuid::new_v4().to_string();
    let directory = harbor
        .project_root(&project)?
        .join("previews")
        .join(&preview);
    fs::create_dir_all(&directory)?;
    fs::write(
        directory.join("manifest.json"),
        r#"{"label":"Fixture","tasks":[{"name":"task"}]}"#,
    )?;
    let deletion = deletion(&project);
    let request = startup(&project, &preview);
    let guard = store.lock_harbor().await;
    let mut start = std::pin::pin!(harbor.handle("harbor.start", &request));
    assert!(matches!(futures_util::poll!(start.as_mut()), Poll::Pending));
    let mut delete = std::pin::pin!(crate::langfuse::request(&store, &deletion));
    assert!(matches!(
        futures_util::poll!(delete.as_mut()),
        Poll::Pending
    ));
    drop(guard);

    let run = start.await?;
    let rejected = delete.await?;
    assert!(
        rejected["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("Finish Harbor runs"))
    );
    assert!(store.has_project(&project)?);
    assert!(
        harbor
            .run_root(&project, field(&run, "id", 36)?)?
            .join("snapshot")
            .is_dir()
    );
    harbor.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn recovery_retries_receipts_and_removes_unredactable_output_after_model_deletion()
-> Result<()> {
    let (data, store, harbor) = fixture(
        r#"
test "$3" = cleanup
runtime=$(dirname "$2")
: > "$runtime/cleanup-attempted"
if [ -f "$runtime/allow-release" ]; then
    /bin/rm "$runtime/../Harbor/local/runs/fixture/job/trial/.confuse-owned-0123456789abcdef01234567.json"
    printf '{"result":true}\n'
else
    printf '{"error":"fixture unavailable"}\n'
fi
"#,
    )?;
    let root = harbor.run_root("local", "fixture")?;
    let trial = root.join("job/trial");
    fs::create_dir_all(trial.join("agent"))?;
    fs::write(
        trial.join("agent/command-output.log"),
        "an original model credential",
    )?;
    let receipt = trial.join(".confuse-owned-0123456789abcdef01234567.json");
    fs::write(&receipt, r#"{"provider":"docker","id":"fixture-sandbox"}"#)?;
    let spec = json!({
        "agent":"codex","provider":"docker","attempts":1,"concurrency":1,
        "model":{"id":"removed-connection","hasKey":true},"taskCount":1,"source":"Fixture",
        "keyFingerprint":key_fingerprint("fixture", &Secrets::from([("CONFUSE_MODEL_KEY".into(),"an original model credential".into())])),
    });
    store.access(|conn| {
        conn.execute(
            "INSERT INTO harbor_runs(project,id,request,name,spec,status,created_at,updated_at,cleanup_pending)
             VALUES('local','fixture','request','Fixture',?1,'interrupted',?2,?2,1)",
            params![spec.to_string(), now()],
        )?;
        Ok(())
    })?;

    let error = harbor.retry_cleanup("local", "fixture").await.unwrap_err();
    assert_eq!(error.to_string(), "fixture unavailable");
    let runtime = data.path().join("test-runtime");
    assert!(runtime.join("cleanup-attempted").is_file());
    assert!(receipt.is_file());
    assert!(!trial.join("agent").exists());
    assert!(harbor.run("local", "fixture")?.cleanup_pending);
    let detail = harbor.detail("local", &harbor.run("local", "fixture")?);
    assert_eq!(detail["outputDiscarded"], true);
    assert_eq!(detail["canExport"], true);

    fs::write(runtime.join("allow-release"), [])?;
    assert_eq!(harbor.retry_cleanup("local", "fixture").await?, true);
    assert!(!root.join("job").exists());
    assert!(!harbor.run("local", "fixture")?.cleanup_pending);
    Ok(())
}

#[tokio::test]
async fn preview_replacement_discard_and_session_cleanup_preserve_run_snapshots() -> Result<()> {
    let (data, store, harbor) = fixture(
        r#"
test "$3" = materialize
printf '{"result":{"tasks":[]}}\n'
"#,
    )?;
    let project = "local";
    let root = harbor.project_root(project)?;
    let storage = root.join("previews");
    let snapshot = root.join("runs/existing/snapshot");
    fs::create_dir_all(&snapshot)?;
    let request = json!({"project":project,"sourceId":Uuid::new_v4().to_string(),"tasks":["one"]});
    let first = harbor.handle("harbor.preview", &request).await?;
    let first_path = storage.join(field(&first, "id", 36)?);
    assert!(first_path.is_dir());

    let second = harbor.handle("harbor.preview", &request).await?;
    let second_id = field(&second, "id", 36)?;
    assert!(!first_path.exists());
    assert!(storage.join(second_id).is_dir());
    assert_eq!(
        harbor
            .handle(
                "harbor.discard-preview",
                &json!({"project":project,"id":second_id})
            )
            .await?,
        true
    );
    assert!(!storage.join(second_id).exists());

    // Previews left behind by an interrupted desktop session are reclaimed at startup.
    fs::create_dir_all(storage.join("abandoned"))?;
    let restarted = Harbor::open(store, data.path().to_owned(), data.path().to_owned())?;
    assert!(!storage.exists());
    assert!(snapshot.is_dir());
    fs::create_dir_all(storage.join("on-quit"))?;
    restarted.discard_all_previews()?.unwrap().await?;
    assert!(!storage.exists());
    assert_eq!(
        fs::read_dir(restarted.state.directory.join(".retired-previews"))?.count(),
        0
    );
    assert!(snapshot.is_dir());
    Ok(())
}
