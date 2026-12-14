//! Long-lived work belongs to the desktop lifetime, independently of renderer windows.
//! Each poller finishes one pass before starting another, even when a tick was missed.
use crate::{
    agents::Collector, datasets, evaluation, experiments, exports, monitors, recap, store::Store,
    topics,
};
use anyhow::Result;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{Interval, MissedTickBehavior},
};

pub(crate) struct Workers {
    stopping: Arc<AtomicBool>,
    tasks: JoinSet<()>,
}

impl Workers {
    pub(crate) fn start(store: Store) -> Self {
        let stopping = Arc::new(AtomicBool::new(false));
        let mut tasks = JoinSet::new();
        tasks.spawn(topics::worker(store.clone()));
        tasks.spawn(recap::worker(store.clone()));
        tasks.spawn(evaluation::worker::worker(store.clone()));
        tasks.spawn(poll_experiments(store.clone()));
        tasks.spawn(poll_legacy_evaluations(store.clone()));
        tasks.spawn(run_blocking(
            store.clone(),
            stopping.clone(),
            1,
            |store, stop| {
                let _ = Collector::new(store.clone()).prepare_queued_connections(stop);
            },
        ));
        tasks.spawn(run_blocking(
            store.clone(),
            stopping.clone(),
            2,
            |store, stop| {
                let collector = Collector::new(store.clone());
                each_project(store, stop, |id| collector.update(id));
            },
        ));
        for poll in [
            monitors::poll_alerts,
            datasets::batch::process_pending,
            exports::poll,
            exports::scheduled::poll,
        ] {
            tasks.spawn(run_blocking(
                store.clone(),
                stopping.clone(),
                3,
                move |store, stop| {
                    each_project(store, stop, |id| poll(store, id));
                },
            ));
        }
        Self { stopping, tasks }
    }

    pub(crate) async fn shutdown(mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.tasks.shutdown().await;
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        // The input channel may disappear without a desktop.quit message.
        self.stopping.store(true, Ordering::Relaxed);
    }
}

fn interval(seconds: u64) -> Interval {
    let mut timer = tokio::time::interval(Duration::from_secs(seconds));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    timer
}

async fn run_blocking(
    store: Store,
    stopping: Arc<AtomicBool>,
    seconds: u64,
    poll: impl Fn(&Store, &AtomicBool) + Copy + Send + 'static,
) {
    let mut timer = interval(seconds);
    loop {
        timer.tick().await;
        let store = store.clone();
        let stop = stopping.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if !stop.load(Ordering::Relaxed) {
                poll(&store, &stop);
            }
        })
        .await;
    }
}

fn each_project(store: &Store, stop: &AtomicBool, poll: impl Fn(&str) -> Result<()>) {
    let Ok(projects) = store.projects() else {
        return;
    };
    for project in projects {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let _ = poll(&project.id);
    }
}

async fn poll_experiments(store: Store) {
    let mut timer = interval(3);
    loop {
        timer.tick().await;
        let Ok(projects) = store.projects() else {
            continue;
        };
        for project in projects {
            let id = &project.id;
            let Ok(runs) = store.resources(id, "experiments") else {
                continue;
            };
            for run in runs
                .into_iter()
                .filter(|run| matches!(run["status"].as_str(), Some("Queued" | "Running")))
            {
                if let Err(error) = experiments::run_experiment(&store, id, &run).await {
                    let _ = store.put_resource(
                        id,
                        "experiments",
                        json!({"id":run["id"],"status":"Failed","error":error.to_string()}),
                    );
                }
            }
        }
    }
}

async fn poll_legacy_evaluations(store: Store) {
    let mut timer = interval(3);
    loop {
        timer.tick().await;
        let Ok(projects) = store.projects() else {
            continue;
        };
        for project in projects {
            let _ = evaluation::legacy_poll::poll_evaluators(&store, &project.id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::stable_id, store::DEFAULT_PROJECT};
    use axum::{Json, Router, routing::post};
    use std::sync::atomic::AtomicUsize;
    use tokio::{
        sync::Notify,
        time::{sleep, timeout},
    };

    #[tokio::test]
    async fn interrupted_experiment_evaluation_requires_a_manual_retry() -> Result<()> {
        check_evaluation_recovery(false).await
    }

    #[tokio::test]
    async fn interrupted_experiment_from_before_evaluation_status_is_recoverable() -> Result<()> {
        check_evaluation_recovery(true).await
    }

    async fn check_evaluation_recovery(legacy: bool) -> Result<()> {
        let project = DEFAULT_PROJECT;
        let store = Store::memory()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let blocked = Arc::new(Notify::new());
        let entered = blocked.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<serde_json::Value>| async move {
                let prompt = body["messages"][0]["content"].as_str().unwrap();
                let result = match counter.fetch_add(1, Ordering::Relaxed) {
                    0 => "stored output",
                    1 => {
                        entered.notify_one();
                        std::future::pending().await
                    }
                    _ if prompt.contains("original reference") => r#"{"value":1}"#,
                    _ => r#"{"value":0}"#,
                };
                Json(json!({"choices":[{"message":{"content":result}}]}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let provider = store.configure_provider(project, json!({
            "name":"fixture","model":"fixture","format":"openai","baseUrl":format!("http://{address}/v1")
        }))?;
        let dataset = store.put_resource(project, "datasets", json!({"name":"items"}))?;
        store.put_resource(
            project,
            "dataset-items",
            json!({
                "datasetId":dataset["id"],"input":"question","expectedOutput":"original reference"
            }),
        )?;
        let judge = store.put_resource(
            project,
            "evaluators",
            json!({
                "id":"judge","name":"Review","provider":provider["id"]
            }),
        )?;
        let job = experiments::queue_experiment(
            &store,
            project,
            json!({
                "name":"interrupted","datasetId":dataset["id"],"provider":provider["id"], "evaluator":"Review"
            }),
        )?;
        let id = job["id"].as_str().unwrap();
        let state = || store.resource(project, "experiments", id).unwrap().unwrap();
        let item = || {
            store
                .resources(project, "experiment-items")
                .unwrap()
                .remove(0)
        };
        let limit = Duration::from_secs(5);
        let workers = Workers::start(store.clone());
        timeout(limit, blocked.notified()).await?;
        workers.shutdown().await;
        assert_eq!(item()["evaluationStatus"], "Running");
        assert_eq!(state()["status"], "Running");
        if legacy {
            // The previous writer persisted Complete plus a durable claim,
            // without marking the item as awaiting an evaluation.
            store.put_resource(
                project,
                "experiment-items",
                json!({
                    "id":item()["id"],"status":"Complete","evaluationStatus":null,"evaluatorId":null
                }),
            )?;
        }

        let workers = Workers::start(store.clone());
        timeout(limit, async {
            while state()["status"] == "Running" {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        workers.shutdown().await;
        let saved = item();
        assert_eq!(saved["status"], "Partial");
        assert_eq!(saved["output"], "stored output");
        assert_eq!(saved["evaluationStatus"], "Interrupted");
        assert!(
            saved["evaluationError"]
                .as_str()
                .unwrap()
                .contains("workspace.evaluate")
        );
        assert!(saved["score"].is_null());
        assert_eq!(state()["status"], "Partial");
        assert_eq!(state()["completed"], 1);
        assert_eq!(state()["failed"], 0);
        assert_eq!(state()["evaluationFailed"], 1);
        let run = experiments::request(
            &store,
            project,
            "experiments.byId",
            &json!({"experimentId":id}),
        )?;
        assert_eq!(run["itemCount"], 1);
        assert_eq!(run["errorCount"], 1);
        let trace = saved["traceId"].as_str().unwrap();
        let duplicate = store
            .transaction(|tx| evaluation::legacy::Claim::reserve(tx, project, trace, judge))?;
        assert!(duplicate.is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        let score = crate::workspace::handle(
            &store,
            project,
            "workspace.evaluate",
            &json!({"traceId":trace,"evaluator":"judge"}),
        )
        .await?
        .unwrap();
        assert_eq!(score["value"], 1);
        assert_eq!(item()["score"], score);
        assert_eq!(item()["evaluationStatus"], "Complete");
        assert!(item()["evaluationError"].is_null());
        assert_eq!(state()["status"], "Complete");
        assert_eq!(state()["evaluationFailed"], 0);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn blocked_experiment_allows_export_and_resumes_once_after_shutdown() -> Result<()> {
        let project = DEFAULT_PROJECT;
        let store = Store::memory()?;
        let folder = tempfile::tempdir()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let blocked = Arc::new(Notify::new());
        let entered = blocked.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                if counter.fetch_add(1, Ordering::Relaxed) == 0 {
                    entered.notify_one();
                    std::future::pending::<()>().await;
                }
                Json(json!({"choices":[{"message":{"content":"result"}}]}))
            }),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let provider = store.configure_provider(project, json!({
            "name":"fixture", "model":"fixture","format":"openai","baseUrl":format!("http://{address}/v1")
        }))?;
        let dataset = store.put_resource(project, "datasets", json!({"name":"items"}))?;
        for id in ["pending", "failed", "legacy"] {
            store.put_resource(
                project,
                "dataset-items",
                json!({"id":id,"datasetId":dataset["id"],"input":id}),
            )?;
        }
        let job = experiments::queue_experiment(
            &store,
            project,
            json!({
                "name":"interrupted","datasetId":dataset["id"],"provider":provider["id"]
            }),
        )?;
        // A restart must not pay for already persisted items, including a
        // failed request and a completed row written before status was added.
        let job_id = job["id"].as_str().unwrap();
        for (item, mut saved) in [
            ("failed", json!({"status":"Failed","error":"fixture"})),
            ("legacy", json!({"output":"existing result"})),
        ] {
            saved["id"] = json!(stable_id(&[job_id, item], 16));
            saved["experimentId"] = json!(job_id);
            saved["datasetItemId"] = json!(item);
            store.put_resource(project, "experiment-items", saved)?;
        }
        store.put_resource(
            project,
            "exports",
            json!({
                "id":"scheduled","nextRunNs":0,"intervalMinutes":60,"directory":folder.path()
            }),
        )?;
        let state = || {
            store
                .resource(project, "experiments", job_id)
                .unwrap()
                .unwrap()
        };

        let workers = Workers::start(store.clone());
        timeout(Duration::from_secs(5), blocked.notified()).await?;
        timeout(Duration::from_secs(5), async {
            while !store
                .resource(project, "exports", "scheduled")
                .unwrap()
                .unwrap()["lastResult"]
                .is_object()
            {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        timeout(Duration::from_secs(2), workers.shutdown()).await?;
        assert_eq!(state()["status"], "Running");
        assert_eq!(store.resources(project, "experiment-items")?.len(), 2);

        let workers = Workers::start(store.clone());
        timeout(Duration::from_secs(5), async {
            while state()["status"] != "Partial" {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        workers.shutdown().await;
        assert_eq!(state()["completed"], 2);
        assert_eq!(state()["failed"], 1);
        assert_eq!(store.resources(project, "experiment-items")?.len(), 3);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(folder.path().read_dir()?.count(), 1);
        server.abort();
        Ok(())
    }
}
