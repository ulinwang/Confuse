use super::*;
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
async fn source_preparation_passes_the_selected_absolute_path_verbatim() -> Result<()> {
    let (data, _store, harbor) = fixture(
        r#"
test "$3" = prepare-source
/bin/cat > "$(dirname "$2")/source-arguments.json"
printf '{"result":{"label":"fixture","tasks":["one"]}}\n'
"#,
    )?;
    let selected = data.path().join("fixture folder ");
    harbor
        .handle(
            "harbor.prepare-local",
            &json!({"project":"local","path":selected}),
        )
        .await?;
    let arguments: Value = serde_json::from_slice(&fs::read(
        data.path().join("test-runtime/source-arguments.json"),
    )?)?;
    assert_eq!(arguments["path"], json!(selected));
    Ok(())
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
    let mut start = std::pin::pin!(harbor.launch(&request, false, None));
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
    let mut start = std::pin::pin!(harbor.launch(&request, false, None));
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
async fn expired_start_has_no_run_and_can_retry_the_same_request() -> Result<()> {
    let (_data, store, harbor) = fixture("exit 0")?;
    let project = "local";
    let preview = Uuid::new_v4().to_string();
    let project_root = harbor.project_root(project)?;
    let source = project_root.join("previews").join(&preview);
    fs::create_dir_all(&source)?;
    fs::write(
        source.join("manifest.json"),
        r#"{"label":"Fixture","tasks":[{"name":"task"}]}"#,
    )?;
    let request = startup(project, &preview);
    let guard = store.lock_harbor().await;
    let deadline_ms = (SystemTime::now().duration_since(UNIX_EPOCH)? + Duration::from_millis(80))
        .as_millis()
        .try_into()?;
    let waiting = harbor.launch(&request, false, Some(deadline_ms));
    assert_eq!(waiting.await.unwrap_err().to_string(), LAUNCH_EXPIRED);
    drop(guard);
    assert!(source.is_dir());
    assert!(!project_root.join("runs").exists());

    let accepted = harbor.launch(&request, false, None).await?;
    let id = field(&accepted, "id", 36)?;
    assert_eq!(harbor.launch(&request, false, None).await?, accepted);
    harbor.shutdown().await;
    let retry = json!({"project":project,"id":id,"requestId":Uuid::new_v4().to_string()});
    assert_eq!(
        harbor
            .launch(&retry, true, Some(0))
            .await
            .unwrap_err()
            .to_string(),
        LAUNCH_EXPIRED
    );
    assert_eq!(fs::read_dir(project_root.join("runs"))?.count(), 1);
    Ok(())
}

#[test]
fn launch_cleans_snapshot_storage_if_copy_exceeds_the_deadline() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (_data, store, harbor) = fixture("exit 1")?;
        let project_root = harbor.project_root("local")?;
        let preview = Uuid::new_v4().to_string();
        let source = project_root.join("previews").join(&preview);
        fs::create_dir_all(&source)?;
        fs::write(
            source.join("manifest.json"),
            r#"{"label":"Fixture","tasks":[{"name":"task"}]}"#,
        )?;
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || hold.recv());
        let request = startup("local", &preview);
        let deadline = Instant::now() + Duration::from_millis(300);
        let mut start = std::pin::pin!(timeout_at(
            deadline,
            harbor.start("local", &request, false, deadline)
        ));
        assert!(matches!(futures_util::poll!(start.as_mut()), Poll::Pending));
        let runs = project_root.join("runs");
        assert_eq!(fs::read_dir(&runs)?.count(), 1);
        assert!(start.await.is_err());
        assert!(source.is_dir());
        let count = store.access(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM harbor_runs", [], |row| {
                    row.get::<_, u32>(0)
                })?,
            )
        })?;
        assert_eq!(count, 0);

        release.send(())?;
        blocker.await??;
        tokio::time::timeout(Duration::from_secs(2), async {
            while fs::read_dir(&runs).is_ok_and(|entries| entries.count() != 0) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        Ok(())
    })
}

#[test]
fn copied_run_snapshot_retains_read_only_directories_and_file_modes() -> Result<()> {
    let data = tempfile::tempdir()?;
    let source = data.path().join("original");
    let assets = source.join("environment/assets");
    fs::create_dir_all(&assets)?;
    fs::write(assets.join("value.txt"), "fixture")?;
    fs::set_permissions(assets.join("value.txt"), fs::Permissions::from_mode(0o644))?;
    fs::set_permissions(&assets, fs::Permissions::from_mode(0o555))?;
    let staging = PendingSnapshot::new(data.path(), "staging")?;
    let target = staging.path().join("snapshot");
    copy_snapshot(&source, &target, Instant::now() + Duration::from_secs(5))?;
    for (path, expected) in [
        ("", 0o700),
        ("environment/assets", 0o555),
        ("environment/assets/value.txt", 0o644),
    ] {
        assert_eq!(
            fs::metadata(target.join(path))?.permissions().mode() & 0o777,
            expected
        );
    }
    drop(staging);
    assert!(!target.exists());
    remove_directory(&source)?;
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
    printf '{"result":{"credentialsVerified":true,"failed":0,"unconfirmedAbsent":0}}\n'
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

    let error = harbor
        .retry_cleanup("local", "fixture", None)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "fixture unavailable");
    let runtime = data.path().join("test-runtime");
    assert!(runtime.join("cleanup-attempted").is_file());
    assert!(receipt.is_file());
    assert!(!trial.join("agent").exists());
    assert!(harbor.run("local", "fixture")?.cleanup_pending);
    let detail = harbor.detail("local", &harbor.run("local", "fixture")?)?;
    assert_eq!(detail["outputDiscarded"], true);
    assert_eq!(detail["canExport"], true);

    fs::write(runtime.join("allow-release"), [])?;
    assert_eq!(harbor.retry_cleanup("local", "fixture", None).await?, true);
    assert!(!root.join("job").exists());
    assert!(!harbor.run("local", "fixture")?.cleanup_pending);
    Ok(())
}

#[tokio::test]
async fn recovery_credentials_are_scoped_to_a_pending_run_and_do_not_change_the_profile()
-> Result<()> {
    let (data, store, harbor) = fixture(
        r#"
test "$3" = cleanup
test "$CONFUSE_SANDBOX_KEY" = replacement-fixture
test -z "${CONFUSE_MODEL_KEY:-}"
runtime=$(dirname "$2")
/bin/cat > "$runtime/cleanup-arguments.json"
/bin/rm "$runtime"/../Harbor/local/runs/*/job/trial/.confuse-sandbox.json
printf '{"result":{"credentialsVerified":true,"failed":0,"unconfirmedAbsent":0}}\n'
"#,
    )?;
    let id = Uuid::new_v4().to_string();
    let generation = Uuid::new_v4().to_string();
    let profile = json!({"provider":"aliyun","region":"cn-beijing","template":"old-template",
        "generation":generation,"verifiedAt":now()});
    let spec = json!({"agent":"oracle","provider":"aliyun","attempts":1,"concurrency":1,
        "profile":profile,"taskCount":1,"source":"Fixture"});
    let root = harbor.run_root("local", &id)?;
    let trial = root.join("job/trial");
    fs::create_dir_all(&trial)?;
    fs::write(root.join("spec.json"), spec.to_string())?;
    let receipt = trial.join(".confuse-sandbox.json");
    fs::write(
        &receipt,
        json!({"id":"owned-sandbox","profile":profile}).to_string(),
    )?;
    results::seal(&root, Some(&Secrets::new()), "interrupted")?;
    store.access(|conn| {
        conn.execute(
            "INSERT INTO harbor_profiles(project,provider,region,template,generation,verified_at)
             VALUES('local','aliyun','cn-beijing','old-template',?1,?2)",
            params![generation, profile["verifiedAt"].as_str()],
        )?;
        conn.execute(
            "INSERT INTO harbor_runs(project,id,request,name,spec,status,created_at,updated_at,cleanup_pending)
             VALUES('local',?1,'request','Fixture',?2,'running',?3,?3,1)",
            params![id, spec.to_string(), now()],
        )?;
        Ok(())
    })?;
    let mut request = json!({"project":"local","id":id,"replacementCredentials":{
        "sameAccount":true,"secrets":{"CONFUSE_SANDBOX_KEY":"replacement-fixture"},"region":"cn-shanghai"
    }});
    assert_eq!(
        harbor
            .handle("harbor.retry-cleanup", &request)
            .await
            .unwrap_err()
            .to_string(),
        "This run is still active"
    );
    harbor.update("local", &id, "interrupted", None, true)?;
    let detail = harbor.handle("harbor.detail", &request).await?;
    assert_eq!(detail["cleanupScope"]["region"], "cn-beijing");
    assert_eq!(
        detail["cleanupScope"]["sandboxIds"],
        json!(["owned-sandbox"])
    );
    assert!(harbor.ensure_profile_unused("local", "aliyun").is_err());

    request["replacementCredentials"]["sameAccount"] = json!(false);
    assert!(
        harbor
            .handle("harbor.retry-cleanup", &request)
            .await
            .is_err()
    );
    assert!(receipt.exists());
    let arguments = data.path().join("test-runtime/cleanup-arguments.json");
    assert!(!arguments.exists());
    request["replacementCredentials"]["sameAccount"] = json!(true);
    assert_eq!(harbor.handle("harbor.retry-cleanup", &request).await?, true);
    assert!(!receipt.exists());
    let sent: Value = serde_json::from_slice(&fs::read(arguments)?)?;
    assert_eq!(sent["replacementProfile"], profile);
    assert!(!sent.to_string().contains("replacement-fixture"));
    assert!(!harbor.run("local", &id)?.cleanup_pending);
    let persisted = profiles::lookup(&store, "local", "aliyun")?.unwrap();
    assert_eq!(serde_json::to_value(persisted)?, profile);
    harbor.ensure_profile_unused("local", "aliyun")?;
    Ok(())
}

#[tokio::test]
async fn cancellation_cannot_overwrite_a_terminal_run_or_signal_a_closed_worker() -> Result<()> {
    let (_data, store, harbor) = fixture("exit 1")?;
    let id = Uuid::new_v4().to_string();
    let spec = json!({"agent":"oracle","provider":"docker","attempts":1,"concurrency":1,
        "taskCount":1,"source":"Fixture"});
    store.access(|conn| {
        conn.execute(
            "INSERT INTO harbor_runs(project,id,request,name,spec,status,created_at,updated_at,error)
             VALUES('local',?1,'request','Fixture',?2,'failed',?3,?3,'terminal error')",
            params![id, spec.to_string(), now()],
        )?;
        Ok(())
    })?;
    let (signal, worker) = watch::channel(None);
    harbor.state.active.lock().unwrap().insert(
        ("local".into(), id.clone()),
        Active {
            signal,
            keys: Secrets::new(),
        },
    );
    assert_eq!(harbor.cancel("local", &id)?, false);
    let run = harbor.run("local", &id)?;
    assert_eq!(run.status, "failed");
    assert_eq!(run.error.as_deref(), Some("terminal error"));
    assert!(!run.cleanup_pending);
    assert!(worker.borrow().is_none());

    drop(worker);
    harbor.update("local", &id, "running", None, true)?;
    assert_eq!(harbor.cancel("local", &id)?, false);
    assert_eq!(harbor.run("local", &id)?.status, "running");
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
