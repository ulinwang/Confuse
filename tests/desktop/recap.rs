use super::Desktop;
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use base64::{Engine, engine::general_purpose::STANDARD};
use confuse::{
    model::{Observation, Record, Trace, iso, now_ns, stable_id},
    store::{DEFAULT_PROJECT, Store},
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

const WEEK: i64 = 7 * 24 * 60 * 60 * 1_000_000_000;
const OLD: i64 = 1_700_000_000_000_000_000;
const CONNECTION: &str = "recap-model";

#[derive(Default)]
struct Model {
    requests: Mutex<Vec<Vec<Value>>>,
    connections: Mutex<Vec<String>>,
    compositions: AtomicUsize,
    fail_composition_at: AtomicUsize,
    pause_composition_at: AtomicUsize,
    pause_at: AtomicUsize,
    entered: AtomicBool,
    invalid_signals: AtomicBool,
    truncate_batches: AtomicBool,
    malformed: AtomicBool,
    broken_batches: Mutex<Vec<usize>>,
    fail_extraction_at: AtomicUsize,
    duplicate_draft: AtomicBool,
}

impl Model {
    fn batches(&self) -> Vec<Vec<String>> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|batch| {
                batch
                    .iter()
                    .map(|row| row["traceId"].as_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    }

    fn wait_until_paused(&self) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !self.entered.load(SeqCst) {
            assert!(
                Instant::now() < deadline,
                "mock model never received the batch"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

async fn complete(
    State(model): State<Arc<Model>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    model
        .connections
        .lock()
        .unwrap()
        .push(body["model"].as_str().unwrap().to_owned());
    let anthropic = body["system"].is_string();
    let messages = body["messages"].as_array().unwrap();
    let input: Value =
        serde_json::from_str(messages.last().unwrap()["content"].as_str().unwrap()).unwrap();
    let result = match input["operation"].as_str().unwrap() {
        "extract" => {
            let traces = input["traces"].as_array().unwrap();
            let batch = {
                let mut calls = model.requests.lock().unwrap();
                calls.push(traces.clone());
                calls.len()
            };
            if model.pause_at.load(SeqCst) == batch {
                model.entered.store(true, SeqCst);
                let until = Instant::now() + Duration::from_secs(10);
                while model.pause_at.load(SeqCst) == batch && Instant::now() < until {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            }
            if anthropic && model.truncate_batches.load(SeqCst) && traces.len() > 2 {
                return truncated_response();
            }
            if !anthropic
                && model.truncate_batches.load(SeqCst)
                && (batch == 1
                    || body["max_tokens"] != 4_096
                    || body.get("max_completion_tokens").is_some())
            {
                return (
                    StatusCode::OK,
                    Json(json!({"choices":[{"message":{"content":"{"},"finish_reason":"length"}]})),
                );
            }
            if model.fail_extraction_at.load(SeqCst) == batch {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
            }
            if model.broken_batches.lock().unwrap().contains(&batch) {
                return (
                    StatusCode::OK,
                    Json(
                        json!({"choices":[{"message":{"content":r#"{"items":[{} {}]}"#},"finish_reason":"stop"}]}),
                    ),
                );
            }
            if model.malformed.swap(false, SeqCst) {
                return (
                    StatusCode::OK,
                    Json(json!({"choices":[{"message":{"content":"This is not JSON"}}]})),
                );
            }
            let mut items: Vec<_> = traces.iter().map(|trace| {
                let prompt = trace["prompt"].as_str().unwrap_or_default();
                let mut item = json!({"traceId": trace["traceId"]});
                if prompt.contains("Draft a launch note") {
                    item["scenario"] = json!({"key":"launch-notes","label":"Prepare launch notes","summary":prompt});
                }
                if let Some(key) = prompt.strip_prefix("Fixture pattern ").and_then(|prompt| prompt.split_whitespace().next()) {
                    item["scenario"] = json!({"key":key,"label":key,"summary":prompt});
                }
                if trace["observations"].to_string().contains("Verification failed") {
                    item["behavior"] = json!({"key":"unchecked-claim","label":"Unchecked release claim","summary":trace["observations"][0]["status"]});
                }
                if prompt == "Make it better." || prompt == "Fix everything." {
                    item["advice"] = json!({"key": if prompt.starts_with("Make") {"success-criteria"} else {"scope"}, "reason":"Specify the output and what counts as success.","rewrite":"Rewrite the notes for customers in three bullets and list only verified changes."});
                }
                if model.invalid_signals.load(SeqCst) {
                    match trace["traceId"].as_str().unwrap() {
                        "invalid-scenario" => item["scenario"]["key"] = json!("发布说明"),
                        "invalid-type" => item["scenario"]["key"] = json!(42),
                        "invalid-field" => {
                            let scenario = item.as_object_mut().unwrap().remove("scenario").unwrap();
                            item["scenarios"] = scenario;
                        }
                        "invalid-behavior" => item["behavior"]["summary"] = json!(" "),
                        "invalid-advice" => item["advice"]["rewrite"] = json!(prompt),
                        _ => {}
                    }
                }
                item
            }).collect();
            items.push(json!({"traceId":"other-project-trace","scenario":{"key":"launch-notes","label":"Foreign","summary":"Fabricated evidence."}}));
            json!({"items": items})
        }
        "compose" => {
            let batch = model.compositions.fetch_add(1, SeqCst) + 1;
            if anthropic
                && model.truncate_batches.load(SeqCst)
                && (input["groups"].as_array().unwrap().len() > 1
                    || body["max_tokens"].as_u64().unwrap_or_default() < 4_096)
            {
                return truncated_response();
            }
            while model.pause_composition_at.load(SeqCst) == batch {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            if model.fail_composition_at.load(SeqCst) == batch {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
            }
            let mut items = input["groups"].as_array().unwrap().iter().map(|group| {
                let (title, content) = if group["kind"] == "prompt" {
                    ("Launch notes", "Draft notes for {{audience}} using {{changes}}.")
                } else {
                    ("Verify release claims", "## Verify each claim\n\nCheck the release source before making a claim.")
                };
                let content = if group["samples"].to_string().contains("source checklist") {
                    format!("{content}\n\nUse the source checklist.")
                } else {
                    content.to_owned()
                };
                json!({"groupId":group["groupId"],"title":title,"description":"Use source evidence for release notes.","content":content})
            }).collect::<Vec<_>>();
            if model.duplicate_draft.swap(false, SeqCst) {
                let mut duplicate = items[0].clone();
                duplicate["content"] = json!("Conflicting draft");
                items.push(duplicate);
            }
            json!({"items":items})
        }
        operation => panic!("unexpected model operation {operation}"),
    };
    let response = if anthropic {
        json!({"content":[{"type":"text","text":result.to_string()}],"stop_reason":"end_turn"})
    } else {
        json!({"choices":[{"message":{"content":result.to_string()}}]})
    };
    (StatusCode::OK, Json(response))
}

fn truncated_response() -> (StatusCode, Json<Value>) {
    let response = json!({
        "content":[{"type":"text","text":"{ \"items\": ["}],
        "stop_reason":"max_tokens",
    });
    (StatusCode::OK, Json(response))
}

async fn serve_model() -> (SocketAddr, Arc<Model>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let model = Arc::new(Model::default());
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .route("/v1/messages", post(complete))
        .with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, model)
}

async fn setup(root: &Path) -> (Store, Arc<Model>) {
    let (address, model) = serve_model().await;
    let store = Store::open(root.join("confuse.sqlite")).unwrap();
    store.configure_provider(DEFAULT_PROJECT, json!({
        "id":CONNECTION,"name":"Recap fixture","format":"openai","model":"fixture","baseUrl":format!("http://{address}/v1/")
    })).unwrap();
    (store, model)
}

fn add_connection(store: &Store, project: &str, id: &str, name: &str, model: &str) {
    let base = store
        .resource(DEFAULT_PROJECT, "llm-connections", CONNECTION)
        .unwrap()
        .unwrap()["baseUrl"]
        .clone();
    store
        .configure_provider(
            project,
            json!({
                "id":id,"name":name,"format":"openai","model":model,"baseUrl":base,
            }),
        )
        .unwrap();
}

fn record(id: &str, source: &str, prompt: &str, failed: bool) -> Record {
    let failure = failed.then(|| "Verification failed".to_owned());
    Record {
        trace: Trace {
            id: id.to_owned(),
            name: source.to_owned(),
            source: source.to_owned(),
            session_id: Some(format!("session-{id}")),
            input: json!(prompt),
            output: json!("Here are the results."),
            start_ns: OLD,
            end_ns: OLD + 100,
            received_ns: OLD + 100,
            ..Default::default()
        },
        observation: Some(Observation {
            id: format!("observation-{id}"),
            trace_id: id.to_owned(),
            kind: "GENERATION".to_owned(),
            level: if failed { "ERROR" } else { "DEFAULT" }.to_owned(),
            status_message: failure,
            input: json!([{"role":"user","content":prompt}]),
            output: json!("Here are the results."),
            start_ns: OLD + 10,
            end_ns: OLD + 100,
            ..Default::default()
        }),
        root: true,
    }
}

fn list(app: &mut Desktop, project: &str, view: &str) -> Vec<Value> {
    app.request("recap.list", json!({"project":project,"view":view}))["items"]
        .as_array()
        .unwrap()
        .clone()
}

fn wait_for_run(app: &mut Desktop, id: &Value, status: &str) -> Value {
    app.wait_for("recap.state", |value| {
        value["run"]["id"] == *id && value["run"]["status"] == status
    })
}

fn launch_note_traces() -> [Record; 2] {
    [
        record(
            "agent-a",
            "Codex",
            "Draft a launch note for the dashboard.",
            true,
        ),
        record(
            "agent-b",
            "Codex",
            "Draft a launch note for existing customers.",
            true,
        ),
    ]
}

fn multi_draft_traces() -> Vec<Record> {
    ["alpha", "bravo", "charlie", "delta"]
        .into_iter()
        .flat_map(|key| {
            (0..3).map(move |index| {
                record(
                    &format!("{key}-{index}"),
                    "SDK",
                    &format!("Fixture pattern {key} sample {index}."),
                    false,
                )
            })
        })
        .collect()
}

fn accept_card(card: &Value) -> Value {
    json!({"cardId":card["id"],"decision":"accept","revision":card["revision"]})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_retries_invalid_signals_without_resubmitting_valid_traces() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    store
        .ingest(
            DEFAULT_PROJECT,
            &[
                record(
                    "invalid-scenario",
                    "SDK",
                    "Draft a launch note for customers.",
                    false,
                ),
                record(
                    "invalid-type",
                    "SDK",
                    "Draft a launch note for the release.",
                    false,
                ),
                record("invalid-behavior", "SDK", "Verify release notes.", true),
                record(
                    "invalid-field",
                    "SDK",
                    "Draft a launch note for the app.",
                    false,
                ),
                record("invalid-advice", "SDK", "Make it better.", false),
                record("valid-empty", "SDK", "Summarize the report.", false),
                record(
                    "valid-scenario",
                    "SDK",
                    "Draft a launch note for the dashboard.",
                    false,
                ),
            ],
        )
        .unwrap();
    model.invalid_signals.store(true, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let failed = app.wait_for("recap.state", |state| {
        matches!(
            state["run"]["status"].as_str(),
            Some("failed" | "succeeded")
        )
    });
    assert_eq!(failed["run"]["id"], initial["run"]["id"]);
    assert_eq!(failed["run"]["status"], "failed", "{failed}");
    assert_eq!(failed["run"]["error"], "invalid-response");
    assert_eq!(failed["run"]["checkedTraces"], 2);
    model.invalid_signals.store(false, SeqCst);

    let retry = app.request("recap.run", json!({}));
    let done = wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(done["run"]["checkedTraces"], 7);
    assert_eq!(
        model.batches()[1],
        [
            "invalid-advice",
            "invalid-behavior",
            "invalid-field",
            "invalid-scenario",
            "invalid-type"
        ]
    );
    assert!(
        list(&mut app, DEFAULT_PROJECT, "pending")
            .iter()
            .any(|card| card["kind"] == "prompt")
    );

    let unchanged = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &unchanged["id"], "succeeded");
    assert_eq!(model.batches().len(), 2);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_reuses_compatible_extractions_after_a_late_draft_failure_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let records = multi_draft_traces();
    store.ingest(DEFAULT_PROJECT, &records).unwrap();
    model.fail_composition_at.store(2, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let failed = wait_for_run(&mut app, &initial["run"]["id"], "failed");
    assert_eq!(failed["run"]["error"], "request-failed");
    assert_eq!(failed["run"]["checkedTraces"], 12);
    assert_eq!(model.batches().len(), 2);
    assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());
    assert!(store.notifications(DEFAULT_PROJECT).unwrap().is_empty());
    app.quit();

    let mut edited = records[0].clone();
    edited.trace.input = json!("Fixture pattern alpha with updated evidence.");
    store.ingest(DEFAULT_PROJECT, &[edited]).unwrap();
    let mut app = Desktop::launch(dir.path());
    let retry = app.request("recap.run", json!({}));
    let done = wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(done["run"]["checkedTraces"], 12);
    assert_eq!(&model.batches()[2..], &[["alpha-0"]]);
    let cards = list(&mut app, DEFAULT_PROJECT, "pending");
    assert_eq!(cards.len(), 4);
    assert!(
        cards
            .iter()
            .any(|card| card["evidence"].to_string().contains("updated evidence"))
    );
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_rechecks_failed_run_extractions_after_the_connection_model_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    store
        .ingest(DEFAULT_PROJECT, &launch_note_traces())
        .unwrap();
    model.fail_composition_at.store(1, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    wait_for_run(&mut app, &initial["run"]["id"], "failed");

    add_connection(
        &store,
        DEFAULT_PROJECT,
        CONNECTION,
        "Recap fixture",
        "new-model",
    );
    let retry = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(
        model.batches(),
        [["agent-a", "agent-b"], ["agent-a", "agent-b"]]
    );
    assert_eq!(
        *model.connections.lock().unwrap(),
        ["fixture", "fixture", "new-model", "new-model"]
    );
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_records_a_failed_run_after_temporary_storage_failure_without_restarting() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    store
        .ingest(DEFAULT_PROJECT, &launch_note_traces())
        .unwrap();
    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER block_recap_failure BEFORE UPDATE OF status ON recap_runs
         WHEN NEW.status='failed' BEGIN SELECT RAISE(FAIL,'temporary write failure'); END;",
    )
    .unwrap();
    model.pause_composition_at.store(1, SeqCst);
    model.fail_composition_at.store(1, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    app.wait_for("recap.state", |state| {
        state["run"]["status"] == "running" && model.compositions.load(SeqCst) == 1
    });
    model.pause_composition_at.store(0, SeqCst);
    thread::sleep(Duration::from_millis(1_200));
    assert_eq!(
        app.request("recap.state", json!({}))["run"]["status"],
        "running"
    );
    db.execute_batch("DROP TRIGGER block_recap_failure")
        .unwrap();

    let failed = wait_for_run(&mut app, &initial["run"]["id"], "failed");
    assert_eq!(failed["run"]["error"], "request-failed");
    let retry = app.request("recap.run", json!({}));
    assert_ne!(retry["id"], initial["run"]["id"]);
    wait_for_run(&mut app, &retry["id"], "succeeded");
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_cancels_an_in_flight_draft_and_frees_its_worker_slot_when_a_project_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let project = store.create_project("Disposable project").unwrap().id;
    let next = store.create_project("Queued project").unwrap().id;
    add_connection(
        &store,
        &project,
        CONNECTION,
        "Disposable connection",
        "disposable-model",
    );
    add_connection(
        &store,
        &next,
        CONNECTION,
        "Queued connection",
        "queued-model",
    );
    store.ingest(&project, &multi_draft_traces()).unwrap();
    store
        .ingest(
            DEFAULT_PROJECT,
            &[record("hold-slot", "SDK", "Summarize the report.", false)],
        )
        .unwrap();
    model.pause_composition_at.store(1, SeqCst);
    let mut app = Desktop::launch(dir.path());
    app.request(
        "recap.configure",
        json!({"project":project,"providerId":CONNECTION}),
    );
    app.wait_for("recap.state", |_| model.compositions.load(SeqCst) == 1);
    model.pause_at.store(3, SeqCst);
    let other = app.request("recap.configure", json!({"providerId":CONNECTION}));
    model.wait_until_paused();
    let queued = app.request(
        "recap.configure",
        json!({"project":next,"providerId":CONNECTION}),
    );
    assert_eq!(queued["run"]["status"], "queued");

    let result = app.request(
        "langfuse.request",
        json!({"procedure":"projects.delete","input":{"projectId":project}}),
    );
    assert_eq!(result["data"], true, "{result}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = app.request("recap.state", json!({"project":next}));
        if state["run"]["status"] == "succeeded" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "deleted project still holds a worker slot: {state}"
        );
        thread::sleep(Duration::from_millis(60));
    }
    assert_eq!(
        app.request("recap.state", json!({}))["run"]["status"],
        "running"
    );
    model.pause_composition_at.store(0, SeqCst);
    model.pause_at.store(0, SeqCst);
    wait_for_run(&mut app, &other["run"]["id"], "succeeded");
    assert_eq!(model.compositions.load(SeqCst), 1);
    assert!(store.notifications(&project).unwrap().is_empty());
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_advice_uses_the_latest_human_question_before_an_anthropic_tool_result() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let tool = json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"lookup","content":"Fix everything."}]});
    let mut asked = record("asked", "SDK", "Make it better.", false);
    asked.trace.input = json!({"messages":[
        {"role":"user","content":"Earlier question."},
        {"role":"user","content":[{"type":"text","text":"Make it better."}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"lookup","name":"lookup"}]},
        tool,
    ]});
    let mut no_human = record("tool-only", "SDK", "", false);
    no_human.trace.input = tool.clone();
    no_human.observation.as_mut().unwrap().input = json!([tool]);
    store.ingest(DEFAULT_PROJECT, &[asked, no_human]).unwrap();
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    wait_for_run(&mut app, &initial["run"]["id"], "succeeded");
    let submissions = model.requests.lock().unwrap();
    assert_eq!(submissions[0][0]["prompt"], "Make it better.");
    assert_eq!(submissions[0][1]["prompt"], "");
    let advice = list(&mut app, DEFAULT_PROJECT, "pending");
    assert_eq!(advice.len(), 1);
    assert_eq!(advice[0]["kind"], "advice");
    assert_eq!(advice[0]["before"], "Make it better.");
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_reports_the_current_connection_until_the_next_run_uses_new_settings() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    add_connection(
        &store,
        DEFAULT_PROJECT,
        "local-fixture",
        "Local fixture",
        "local-model",
    );
    store
        .ingest(DEFAULT_PROJECT, &multi_draft_traces())
        .unwrap();
    model.pause_at.store(1, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    assert_eq!(initial["run"]["providerId"], CONNECTION);
    model.wait_until_paused();
    let saved = app.request("recap.configure", json!({"providerId":"local-fixture"}));
    assert_eq!(saved["providerId"], "local-fixture");
    assert_eq!(saved["run"]["providerId"], CONNECTION);
    assert_eq!(saved["run"]["connectionName"], "Recap fixture");
    assert_eq!(saved["run"]["model"], "fixture");
    model.pause_at.store(0, SeqCst);
    wait_for_run(&mut app, &initial["run"]["id"], "succeeded");
    assert!(
        model
            .connections
            .lock()
            .unwrap()
            .iter()
            .all(|name| name == "fixture")
    );

    store
        .ingest(
            DEFAULT_PROJECT,
            &[record("new-trace", "SDK", "Summarize the report.", false)],
        )
        .unwrap();
    let next = app.request("recap.run", json!({}));
    assert_eq!(next["providerId"], "local-fixture");
    let done = wait_for_run(&mut app, &next["id"], "succeeded");
    assert_eq!(done["run"]["connectionName"], "Local fixture");
    assert_eq!(done["run"]["model"], "local-model");
    assert_eq!(
        model.connections.lock().unwrap().last().unwrap(),
        "local-model"
    );
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_regenerates_pending_drafts_when_their_evidence_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    store
        .ingest(DEFAULT_PROJECT, &launch_note_traces())
        .unwrap();
    let mut app = Desktop::launch(dir.path());
    let first = app.request("recap.configure", json!({"providerId":CONNECTION}));
    wait_for_run(&mut app, &first["run"]["id"], "succeeded");
    let original = list(&mut app, DEFAULT_PROJECT, "pending");
    assert_eq!(original.len(), 2);
    assert_eq!(model.compositions.load(SeqCst), 1);

    let mut edited = record(
        "agent-a",
        "Codex",
        "Draft a launch note using the source checklist.",
        true,
    );
    edited.observation.as_mut().unwrap().status_message =
        Some("Verification failed to use the source checklist.".to_owned());
    store.ingest(DEFAULT_PROJECT, &[edited]).unwrap();
    let run = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &run["id"], "succeeded");
    let refreshed = list(&mut app, DEFAULT_PROJECT, "pending");
    assert_eq!(refreshed.len(), 2);
    for old in &original {
        let new = refreshed
            .iter()
            .find(|card| card["id"] == old["id"])
            .unwrap();
        assert_eq!(new["evidenceCount"], old["evidenceCount"]);
        assert_ne!(new["evidence"], old["evidence"]);
        assert!(
            new["content"]
                .as_str()
                .unwrap()
                .contains("Use the source checklist."),
            "{new}"
        );
        assert_ne!(new["revision"], old["revision"]);
        let refusal = app.exchange("recap.decide", accept_card(old));
        assert!(
            refusal["error"]
                .as_str()
                .is_some_and(|error| error.contains("Recap card changed")),
            "{refusal}"
        );
    }
    assert_eq!(model.compositions.load(SeqCst), 2);

    let run = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &run["id"], "succeeded");
    assert_eq!(model.compositions.load(SeqCst), 2);
    assert_eq!(list(&mut app, DEFAULT_PROJECT, "pending"), refreshed);

    let legacy_id = refreshed[0]["id"].as_str().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    db.execute(
        "UPDATE recap_cards SET data=json_remove(data,'$.draftEvidence') WHERE project=?1 AND id=?2",
        [DEFAULT_PROJECT, legacy_id],
    ).unwrap();
    let legacy = list(&mut app, DEFAULT_PROJECT, "pending");
    let legacy = legacy.iter().find(|card| card["id"] == legacy_id).unwrap();
    let refusal = app.exchange("recap.decide", accept_card(legacy));
    assert!(
        refusal["error"]
            .as_str()
            .is_some_and(|error| error.contains("Run Recap again")),
        "{refusal}"
    );

    let run = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &run["id"], "succeeded");
    assert_eq!(model.compositions.load(SeqCst), 3);
    for card in list(&mut app, DEFAULT_PROJECT, "pending") {
        assert_eq!(
            app.request("recap.decide", accept_card(&card))["status"],
            "accepted"
        );
    }
    let prompts = store.resources(DEFAULT_PROJECT, "prompts").unwrap();
    let skills = store.resources(DEFAULT_PROJECT, "skills").unwrap();
    assert!(
        prompts[0]["prompt"]
            .as_str()
            .unwrap()
            .contains("Use the source checklist.")
    );
    assert!(
        skills[0]["content"]
            .as_str()
            .unwrap()
            .contains("Use the source checklist.")
    );
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_task_set_keeps_a_deleted_prompt_version_distinct_from_its_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = setup(dir.path()).await;
    store
        .ingest(DEFAULT_PROJECT, &launch_note_traces())
        .unwrap();
    let mut app = Desktop::launch(dir.path());
    let first = app.request("recap.configure", json!({"providerId":CONNECTION}));
    wait_for_run(&mut app, &first["run"]["id"], "succeeded");
    let pending = list(&mut app, DEFAULT_PROJECT, "pending");
    let prompt = pending
        .iter()
        .find(|card| card["kind"] == "prompt")
        .unwrap();
    let accepted = app.request("recap.decide", accept_card(prompt));
    let original = &accepted["asset"];
    let id = original["id"].as_str().unwrap();
    let before = list(&mut app, DEFAULT_PROJECT, "task-set");
    assert_eq!(before[0]["asset"]["id"], id);

    assert!(
        store
            .delete_resource(DEFAULT_PROJECT, "prompts", id)
            .unwrap()
    );
    let replacement = store
        .put_resource(
            DEFAULT_PROJECT,
            "prompts",
            json!({
                "name":original["name"],"prompt":"A different prompt with the same name."
            }),
        )
        .unwrap();
    assert_eq!(replacement["version"], original["version"]);
    assert_ne!(replacement["id"], id);

    let after = list(&mut app, DEFAULT_PROJECT, "task-set");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["asset"]["id"], id);
    assert_eq!(after[0]["asset"]["available"], false);
    assert_eq!(before[0]["asset"]["available"], true);
    assert_eq!(after[0]["content"], prompt["content"]);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_reviews_all_history_and_combines_incremental_evidence() {
    const EARLIER_TRACE: &str = "z-old-agent";
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let primary = record(
        EARLIER_TRACE,
        "Codex",
        "Draft a launch note for the new dashboard.",
        true,
    );
    let mut records = vec![primary];
    for idx in 0..130 {
        records.push(record(
            &format!("old-sdk-{idx:02}"),
            "SDK",
            "Summarize the completed report.",
            false,
        ));
    }
    store.ingest(DEFAULT_PROJECT, &records).unwrap();
    let other = store.create_project("Other project").unwrap().id;
    store
        .ingest(
            &other,
            &[record(
                "other-project-trace",
                "SDK",
                "Draft a launch note",
                true,
            )],
        )
        .unwrap();
    let mut app = Desktop::launch(dir.path());
    assert!(app.request("recap.state", json!({}))["providerId"].is_null());
    assert!(model.batches().is_empty());

    model.pause_at.store(1, SeqCst);
    let enabled = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let first_id = &enabled["run"]["id"];
    assert_eq!(enabled["run"]["kind"], "initial");
    model.wait_until_paused();
    assert_eq!(
        app.request("desktop.get-state", json!({}))["onboarded"],
        false
    );
    assert_eq!(
        app.request("recap.state", json!({}))["run"]["status"],
        "running"
    );
    assert_eq!(app.request("recap.run", json!({}))["id"], *first_id);
    model.pause_at.store(0, SeqCst);
    let first = wait_for_run(&mut app, first_id, "succeeded");
    assert_eq!(first["run"]["checkedTraces"], 131);
    let initial = model.batches();
    assert!(initial.len() > 1);
    assert_eq!(initial.iter().flatten().count(), 131);
    assert!(initial.iter().flatten().any(|id| id == EARLIER_TRACE));
    assert!(
        initial
            .iter()
            .flatten()
            .all(|id| id != "other-project-trace")
    );
    assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());
    assert_eq!(
        store.notifications(DEFAULT_PROJECT).unwrap()[0]["source"],
        "recap"
    );

    let unchanged = app.request("recap.run", json!({}));
    let unchanged = wait_for_run(&mut app, &unchanged["id"], "succeeded");
    assert_eq!(unchanged["run"]["totalTraces"], 0);
    assert_eq!(unchanged["run"]["checkedTraces"], 0);
    assert_eq!(model.batches(), initial);

    store
        .ingest(
            DEFAULT_PROJECT,
            &[record(
                "imported-late",
                "SDK",
                "Draft a launch note for the new editor.",
                true,
            )],
        )
        .unwrap();
    let mut observation_only = records[1].clone();
    observation_only
        .observation
        .as_mut()
        .unwrap()
        .status_message = Some("The source was checked a second time.".to_owned());
    store.ingest(DEFAULT_PROJECT, &[observation_only]).unwrap();
    let next = app.request("recap.run", json!({}));
    let done = wait_for_run(&mut app, &next["id"], "succeeded");
    assert_eq!(done["run"]["totalTraces"], 2);
    assert_eq!(done["run"]["analyzedTraces"], 2);
    assert_eq!(done["nextWeeklyAt"], first["nextWeeklyAt"]);
    let calls = model.batches();
    let mut changed: Vec<_> = calls[initial.len()..]
        .iter()
        .flatten()
        .map(String::as_str)
        .collect();
    changed.sort_unstable();
    assert_eq!(changed, ["imported-late", "old-sdk-00"]);
    let cards = list(&mut app, DEFAULT_PROJECT, "pending");
    assert_eq!(cards.len(), 2);
    for card in cards {
        assert_eq!(card["evidenceCount"], 2);
        assert!(
            card["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["traceId"] == EARLIER_TRACE)
        );
    }
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 3);
    assert!(store.notifications(&other).unwrap().is_empty());
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_decisions_save_the_existing_assets_and_roll_back_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let another = store.create_project("Another project").unwrap().id;
    store
        .ingest(
            DEFAULT_PROJECT,
            &[
                record(
                    "agent-a",
                    "Codex",
                    "Draft a launch note for the new dashboard.",
                    true,
                ),
                record(
                    "agent-b",
                    "Codex",
                    "Draft a launch note for existing customers.",
                    true,
                ),
                record("advice-1", "SDK", "Make it better.", false),
                record("advice-2", "SDK", "Fix everything.", false),
            ],
        )
        .unwrap();
    let mut app = Desktop::launch(dir.path());
    model.malformed.store(true, SeqCst);
    let first = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let failed = wait_for_run(&mut app, &first["run"]["id"], "failed");
    assert_eq!(failed["run"]["error"], "invalid-response");
    assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());
    assert!(store.notifications(DEFAULT_PROJECT).unwrap().is_empty());
    let retry = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &retry["id"], "succeeded");
    let cards = list(&mut app, DEFAULT_PROJECT, "pending");
    assert_eq!(cards.len(), 4);
    let find = |predicate: fn(&Value) -> bool| cards.iter().find(|card| predicate(card)).unwrap();
    let prompt = find(|card| card["kind"] == "prompt");
    let skill = find(|card| card["kind"] == "skill");
    let advice = find(|card| card["before"] == "Make it better.");
    let dismiss = find(|card| card["before"] == "Fix everything.");
    assert!(advice["after"].as_str().unwrap().contains("customers"));
    assert!(list(&mut app, &another, "pending").is_empty());
    assert!(
        app.exchange(
            "recap.decide",
            json!({"project":another,"cardId":prompt["id"],"decision":"accept"})
        )["error"]
            .is_string()
    );

    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER simulate_recap_failure BEFORE UPDATE OF status ON recap_cards
        WHEN NEW.status='accepted' BEGIN SELECT RAISE(ABORT,'simulated database error'); END;",
    )
    .unwrap();
    let accept = accept_card(prompt);
    assert!(app.exchange("recap.decide", accept.clone())["error"].is_string());
    assert!(
        store
            .resources(DEFAULT_PROJECT, "prompts")
            .unwrap()
            .is_empty()
    );
    assert_eq!(list(&mut app, DEFAULT_PROJECT, "pending").len(), 4);
    db.execute_batch("DROP TRIGGER simulate_recap_failure")
        .unwrap();

    let adopted_prompt = app.request("recap.decide", accept.clone());
    assert_eq!(app.request("recap.decide", accept), adopted_prompt);
    let prompts = store.resources(DEFAULT_PROJECT, "prompts").unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(adopted_prompt["asset"]["id"], prompts[0]["id"]);
    assert!(
        prompts[0]["prompt"]
            .as_str()
            .unwrap()
            .contains("{{audience}}")
    );
    let adopted_skill = app.request("recap.decide", accept_card(skill));
    let skills = store.resources(DEFAULT_PROJECT, "skills").unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(adopted_skill["asset"]["id"], skills[0]["id"]);
    assert_eq!(skills[0]["files"][0]["content"], skill["content"]);
    app.request("recap.decide", accept_card(advice));
    app.request(
        "recap.decide",
        json!({"cardId":dismiss["id"],"decision":"dismiss"}),
    );
    let saved = list(&mut app, DEFAULT_PROJECT, "task-set");
    assert_eq!(saved.len(), 2);
    assert!(
        saved
            .iter()
            .any(|card| card["kind"] == "advice" && card["description"] == advice["description"])
    );
    assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());
    app.quit();

    let mut app = Desktop::launch(dir.path());
    let rerun = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &rerun["id"], "succeeded");
    assert_eq!(list(&mut app, DEFAULT_PROJECT, "task-set"), saved);
    assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());
    assert_eq!(store.resources(DEFAULT_PROJECT, "skills").unwrap().len(), 1);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_resumes_a_checkpoint_and_coalesces_an_overdue_week() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    model.pause_at.store(2, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let empty = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let empty_run = wait_for_run(&mut app, &empty["run"]["id"], "succeeded");
    assert_eq!(empty_run["run"]["checkedTraces"], 0);
    assert!(model.batches().is_empty());

    let records = (0..28)
        .map(|idx| {
            record(
                &format!("resume-{idx:02}"),
                "SDK",
                "Summarize the October report.",
                false,
            )
        })
        .collect::<Vec<_>>();
    store.ingest(DEFAULT_PROJECT, &records).unwrap();
    let active = app.request("recap.run", json!({}));
    model.wait_until_paused();
    assert!(
        app.request("recap.state", json!({}))["run"]["checkedTraces"]
            .as_u64()
            .unwrap()
            > 0
    );
    let completed_batch = model.batches()[0].clone();
    app.quit();
    model.pause_at.store(0, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let recovered = wait_for_run(&mut app, &active["id"], "succeeded");
    assert_eq!(recovered["run"]["checkedTraces"], 28);
    assert!(
        model.batches()[2..]
            .iter()
            .flatten()
            .all(|id| !completed_batch.contains(id))
    );
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 2);

    let due = now_ns() - 3 * WEEK - 60 * 1_000_000_000;
    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    store
        .ingest(
            DEFAULT_PROJECT,
            &[record(
                "overdue-import",
                "SDK",
                "Summarize the December report.",
                false,
            )],
        )
        .unwrap();
    model.entered.store(false, SeqCst);
    model.pause_at.store(model.batches().len() + 1, SeqCst);
    db.execute(
        "UPDATE recap_settings SET next_weekly_ns=?1 WHERE project='local'",
        [due],
    )
    .unwrap();
    model.wait_until_paused();
    let active = app.request("recap.state", json!({}))["run"].clone();
    assert_eq!(active["kind"], "weekly");
    assert_eq!(app.request("recap.run", json!({}))["id"], active["id"]);
    model.pause_at.store(0, SeqCst);
    let done = wait_for_run(&mut app, &active["id"], "succeeded");
    assert_eq!(done["nextWeeklyAt"], iso(due + 4 * WEEK));
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 3);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_manual_snapshot_before_a_weekly_boundary_preserves_the_weekly_run() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    wait_for_run(&mut app, &initial["run"]["id"], "succeeded");

    store
        .ingest(
            DEFAULT_PROJECT,
            &[record("in-manual", "SDK", "Summarize the draft.", false)],
        )
        .unwrap();
    model.pause_at.store(1, SeqCst);
    let manual = app.request("recap.run", json!({}));
    assert_eq!(manual["kind"], "manual");
    model.wait_until_paused();
    assert_eq!(model.batches(), [["in-manual"]]);

    store
        .ingest(
            DEFAULT_PROJECT,
            &[record(
                "before-weekly",
                "SDK",
                "Summarize the approval.",
                false,
            )],
        )
        .unwrap();
    let due = now_ns();
    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    let started: i64 = db
        .query_row(
            "SELECT started_ns FROM recap_runs WHERE id=?1",
            [manual["id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(started < due);
    db.execute(
        "UPDATE recap_settings SET next_weekly_ns=?2 WHERE project=?1",
        rusqlite::params![DEFAULT_PROJECT, due],
    )
    .unwrap();

    // Release the manual batch and hold the weekly batch so the due date can be checked between them.
    model.entered.store(false, SeqCst);
    model.pause_at.store(2, SeqCst);
    let between = app.wait_for("recap.state", |state| {
        state["run"]["id"] != manual["id"] || state["run"]["status"] == "succeeded"
    });
    assert_eq!(between["nextWeeklyAt"], iso(due));
    model.wait_until_paused();
    let active = app.request("recap.state", json!({}));
    assert_eq!(active["run"]["kind"], "weekly");
    assert_eq!(model.batches(), [["in-manual"], ["before-weekly"]]);
    model.pause_at.store(0, SeqCst);
    let done = wait_for_run(&mut app, &active["run"]["id"], "succeeded");
    assert_eq!(done["run"]["analyzedTraces"], 1);
    assert_eq!(done["nextWeeklyAt"], iso(due + WEEK));
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_reviews_text_parts_from_ingested_otlp_messages() {
    const TRACE_ID: &str = "0123456789abcdef0123456789abcdef";
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let key = store.create_key(DEFAULT_PROJECT, "sdk").unwrap();
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    wait_for_run(&mut app, &initial["run"]["id"], "succeeded");
    let desktop = app.request("desktop.get-state", json!({}));
    let endpoint = desktop["sdkEndpoint"].as_str().unwrap();
    let inputs = json!([
        {"role":"system","parts":[{"type":"text","content":"System instructions."}]},
        {"role":"user","parts":[{"type":"text","content":"Earlier question."}]},
        {"role":"user","parts":[
            {"type":"text","content":"Summarize the changelog."},
            {"type":"text","content":"Include verified changes only."}
        ]}
    ]);
    let outputs = json!([{"role":"assistant","parts":[
        {"type":"tool_call","id":"lookup","name":"find_release","arguments":{"marker":"Internal fixture."}},
        {"type":"text","content":"Two releases shipped."},
        {"type":"text","content":"Both verified."}
    ],"finish_reason":"stop"}]);
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{endpoint}/api/public/otel/v1/traces"))
        .header(
            "authorization",
            format!(
                "Basic {}",
                STANDARD.encode(format!("{}:{}", key.public_key, key.secret_key))
            ),
        )
        .json(&json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
            "traceId":TRACE_ID,"spanId":"0123456789abcdef","name":"gen ai fixture",
            "startTimeUnixNano":OLD.to_string(),"endTimeUnixNano":(OLD + 100).to_string(),
            "attributes":[
                {"key":"gen_ai.request.model","value":{"stringValue":"fixture"}},
                {"key":"gen_ai.input.messages","value":{"stringValue":inputs.to_string()}},
                {"key":"gen_ai.output.messages","value":{"stringValue":outputs.to_string()}}
            ]
        }]}]}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let trace = store.trace(DEFAULT_PROJECT, TRACE_ID).unwrap().unwrap();
    assert_eq!(trace.input, inputs);
    assert_eq!(trace.output, outputs);

    // This is the cache entry left by a Recap that found no text in the same Trace.
    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    db.execute(
        "INSERT INTO recap_summaries(project,trace,fingerprint,signals) VALUES(?1,?2,?3,?4)",
        rusqlite::params![
            DEFAULT_PROJECT,
            TRACE_ID,
            stable_id(&["null"], 32),
            r#"{"source":"","scenario":null,"behavior":null,"advice":null}"#
        ],
    )
    .unwrap();

    let run = app.request("recap.run", json!({}));
    let done = wait_for_run(&mut app, &run["id"], "succeeded");
    assert_eq!(done["run"]["checkedTraces"], 1);
    assert_eq!(done["run"]["analyzedTraces"], 1);
    assert_eq!(model.batches(), [[TRACE_ID]]);
    let submissions = model.requests.lock().unwrap();
    let evidence = &submissions[0][0];
    assert_eq!(
        evidence["prompt"],
        "Summarize the changelog.\nInclude verified changes only."
    );
    assert_eq!(evidence["reply"], "Two releases shipped.\nBoth verified.");
    assert_eq!(evidence["observations"][0]["output"], evidence["reply"]);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_cancels_an_edited_connection_before_sending_another_batch() {
    let dir = tempfile::tempdir().unwrap();
    let (store, original) = setup(dir.path()).await;
    let (new_address, replacement) = serve_model().await;
    store
        .ingest(DEFAULT_PROJECT, &multi_draft_traces())
        .unwrap();
    original.pause_at.store(1, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    original.wait_until_paused();

    app.request(
        "workspace.save",
        json!({"project":DEFAULT_PROJECT,"kind":"llm-connections","data":{
            "id":CONNECTION,"name":"Recap fixture","format":"openai","model":"replacement",
            "baseUrl":format!("http://{new_address}/v1/"),
        }}),
    );
    let failed = wait_for_run(&mut app, &initial["run"]["id"], "failed");
    assert_eq!(failed["run"]["error"], "connection-changed");
    assert_eq!(original.batches().len(), 1);
    assert!(replacement.batches().is_empty());
    original.pause_at.store(0, SeqCst);

    let retry = app.request("recap.run", json!({}));
    let done = wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(done["run"]["model"], "replacement");
    assert_eq!(replacement.batches().iter().flatten().count(), 12);
    assert_eq!(original.batches().len(), 1);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_weekly_requires_reselection_when_a_project_shadows_its_connection() {
    let dir = tempfile::tempdir().unwrap();
    let (store, organization_model) = setup(dir.path()).await;
    let (project_address, project_model) = serve_model().await;
    let base = store
        .resource(DEFAULT_PROJECT, "llm-connections", CONNECTION)
        .unwrap()
        .unwrap()["baseUrl"]
        .clone();
    store
        .put_resource(
            DEFAULT_PROJECT,
            "organization-llm-connections",
            json!({
                "id":"inherited","name":"Shared name","format":"openai","model":"organization",
                "baseUrl":base,"scope":"organization","hasKey":false,
            }),
        )
        .unwrap();
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":"inherited"}));
    wait_for_run(&mut app, &initial["run"]["id"], "succeeded");
    app.request(
        "workspace.save",
        json!({"project":DEFAULT_PROJECT,"kind":"llm-connections","data":{
            "id":"override","name":"Shared name","format":"openai","model":"project",
            "baseUrl":format!("http://{project_address}/v1/"),
        }}),
    );
    store
        .ingest(
            DEFAULT_PROJECT,
            &[record(
                "new-weekly-trace",
                "SDK",
                "Summarize the report.",
                false,
            )],
        )
        .unwrap();
    let state = app.request("recap.state", json!({}));
    assert!(
        !state["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "inherited")
    );
    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    db.execute(
        "UPDATE recap_settings SET next_weekly_ns=?1 WHERE project='local'",
        [now_ns() - 1],
    )
    .unwrap();
    let done = app.wait_for("recap.state", |state| {
        state["run"]["kind"] == "weekly"
            && matches!(
                state["run"]["status"].as_str(),
                Some("failed" | "succeeded")
            )
    });
    assert_eq!(done["run"]["status"], "failed", "{done}");
    assert_eq!(done["run"]["error"], "connection-unavailable");
    assert!(organization_model.batches().is_empty());
    assert!(project_model.batches().is_empty());

    app.request("recap.configure", json!({"providerId":"override"}));
    let retry = app.request("recap.run", json!({}));
    wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(project_model.batches(), [["new-weekly-trace"]]);
    assert!(organization_model.batches().is_empty());
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_backs_off_an_initial_failure_and_retries_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    store
        .ingest(
            DEFAULT_PROJECT,
            &[record("first", "SDK", "Summarize the report.", false)],
        )
        .unwrap();
    model.malformed.store(true, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let failed = wait_for_run(&mut app, &initial["run"]["id"], "failed");
    let retry_at = failed["nextRetryAt"]
        .as_str()
        .expect("retry should be scheduled");
    assert!(retry_at > failed["run"]["finishedAt"].as_str().unwrap());
    assert!(failed["nextWeeklyAt"].is_null());
    app.quit();

    let db = rusqlite::Connection::open(dir.path().join("confuse.sqlite")).unwrap();
    let backoff = || {
        db.query_row(
            "SELECT s.next_weekly_ns-r.finished_ns FROM recap_settings s
         JOIN recap_runs r ON r.project=s.project WHERE s.project='local'
         ORDER BY r.queued_ns DESC LIMIT 1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
    };
    let first_delay = backoff();
    assert!(first_delay > 0);
    let make_due = || {
        db.execute(
            "UPDATE recap_settings SET next_weekly_ns=?1 WHERE project='local'",
            [now_ns() - 1],
        )
        .unwrap()
    };
    model.malformed.store(true, SeqCst);
    make_due();
    let mut app = Desktop::launch(dir.path());
    let second = app.wait_for("recap.state", |state| {
        state["run"]["id"] != initial["run"]["id"] && state["run"]["status"] == "failed"
    });
    assert_eq!(second["run"]["kind"], "initial");
    assert_eq!(backoff(), 2 * first_delay);

    make_due();
    let success = app.wait_for("recap.state", |state| state["run"]["status"] == "succeeded");
    assert_ne!(success["run"]["id"], second["run"]["id"]);
    assert!(success["nextRetryAt"].is_null());
    assert_eq!(backoff(), WEEK);
    assert_eq!(model.batches(), [["first"], ["first"], ["first"]]);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_rechecks_the_immediate_followup_and_keeps_changes_during_analysis_dirty() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let session_trace = |id, prompt, offset| {
        let mut trace = record(id, "SDK", prompt, false);
        trace.trace.start_ns = OLD + offset;
        trace.trace.session_id = Some("session".into());
        trace
    };
    store
        .ingest(
            DEFAULT_PROJECT,
            &[
                session_trace("earlier", "Review the notes.", 1),
                session_trace("later", "Summarize the notes.", 3),
            ],
        )
        .unwrap();
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    wait_for_run(&mut app, &initial["run"]["id"], "succeeded");

    let between = session_trace("between", "Add examples.", 2);
    store.ingest(DEFAULT_PROJECT, &[between]).unwrap();
    model.pause_at.store(2, SeqCst);
    let first = app.request("recap.run", json!({}));
    model.wait_until_paused();
    let edited = session_trace("between", "Add two examples.", 2);
    store.ingest(DEFAULT_PROJECT, &[edited]).unwrap();
    model.pause_at.store(0, SeqCst);
    let first = wait_for_run(&mut app, &first["id"], "succeeded");
    assert_eq!(first["run"]["totalTraces"], 2);
    let second = app.request("recap.run", json!({}));
    let second = wait_for_run(&mut app, &second["id"], "succeeded");
    assert_eq!(second["run"]["totalTraces"], 2);
    assert_eq!(model.batches()[1], ["between", "earlier"]);
    assert_eq!(model.batches()[2], ["between", "earlier"]);
    {
        let calls = model.requests.lock().unwrap();
        assert_eq!(calls[1][1]["followup"], "Add examples.");
        assert_eq!(calls[2][1]["followup"], "Add two examples.");
    }

    app.request(
        "langfuse.request",
        json!({"procedure":"traces.deleteMany","input":{
            "projectId":DEFAULT_PROJECT,"traceIds":["between"],
        }}),
    );
    let last = app.request("recap.run", json!({}));
    let last = wait_for_run(&mut app, &last["id"], "succeeded");
    assert_eq!(last["run"]["totalTraces"], 1);
    let calls = model.requests.lock().unwrap();
    assert_eq!(calls[3][0]["traceId"], "earlier");
    assert_eq!(calls[3][0]["followup"], "Summarize the notes.");
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_recomposes_after_a_draft_source_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let records = [
        record(
            "removed",
            "SDK",
            "Draft a launch note for a removed feature.",
            false,
        ),
        record(
            "first",
            "SDK",
            "Draft a launch note for bulk editing.",
            false,
        ),
        record(
            "second",
            "SDK",
            "Draft a launch note for new filters.",
            false,
        ),
    ];
    store.ingest(DEFAULT_PROJECT, &records).unwrap();
    model.pause_composition_at.store(1, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    app.wait_for("recap.state", |_| model.compositions.load(SeqCst) == 1);
    let deleted = app.request("langfuse.request", json!({
        "procedure":"traces.deleteMany","input":{"projectId":DEFAULT_PROJECT,"traceIds":["removed"]},
    }));
    assert!(deleted.get("error").is_none(), "{deleted}");
    model.pause_composition_at.store(0, SeqCst);
    let first = wait_for_run(&mut app, &initial["run"]["id"], "succeeded");
    assert_eq!(first["run"]["cardsCreated"], 0);
    assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());

    let retry = app.request("recap.run", json!({}));
    let repaired = wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(repaired["run"]["analyzedTraces"], 0);
    assert_eq!(repaired["run"]["cardsCreated"], 1);
    assert_eq!(model.batches().len(), 1);
    assert_eq!(model.compositions.load(SeqCst), 2);
    let cards = list(&mut app, DEFAULT_PROJECT, "pending");
    assert_eq!(cards[0]["evidenceCount"], 2);
    assert_eq!(cards[0]["evidence"][0]["traceId"], "first");
    assert_eq!(cards[0]["evidence"][1]["traceId"], "second");
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_splits_a_broken_object_once_and_never_retries_a_single_item() {
    for (count, broken, status, sizes) in [
        (8, vec![1], "succeeded", vec![8, 4, 4]),
        (8, vec![1, 2], "failed", vec![8, 4]),
        (1, vec![1], "failed", vec![1]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, model) = setup(dir.path()).await;
        let records = (0..count)
            .map(|i| record(&format!("trace-{i}"), "SDK", "Summarize the report.", false))
            .collect::<Vec<_>>();
        store.ingest(DEFAULT_PROJECT, &records).unwrap();
        *model.broken_batches.lock().unwrap() = broken;
        let mut app = Desktop::launch(dir.path());
        let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
        let state = wait_for_run(&mut app, &initial["run"]["id"], status);
        let batches = model.batches();
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), sizes);
        if status == "succeeded" {
            assert_eq!(batches[1..].concat(), batches[0]);
            assert_eq!(state["run"]["checkedTraces"], count);
            assert_eq!(state["run"]["analyzedTraces"], count);
        } else {
            assert_eq!(state["run"]["error"], "invalid-response");
        }
        app.quit();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_keeps_valid_extractions_when_the_second_half_fails() {
    for (broken, failed_request, error) in [
        (vec![1, 3], 0, "invalid-response"),
        (vec![1], 3, "request-failed"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, model) = setup(dir.path()).await;
        store
            .ingest(DEFAULT_PROJECT, &launch_note_traces())
            .unwrap();
        *model.broken_batches.lock().unwrap() = broken;
        model.fail_extraction_at.store(failed_request, SeqCst);
        let mut app = Desktop::launch(dir.path());
        let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
        let failed = wait_for_run(&mut app, &initial["run"]["id"], "failed");
        assert_eq!(failed["run"]["error"], error);
        assert_eq!(failed["run"]["checkedTraces"], 1);
        assert_eq!(model.compositions.load(SeqCst), 0);
        assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());

        let retry = app.request("recap.run", json!({}));
        let done = wait_for_run(&mut app, &retry["id"], "succeeded");
        assert_eq!(done["run"]["analyzedTraces"], 1);
        assert_eq!(done["run"]["cardsCreated"], 2);
        assert_eq!(
            &model.batches()[1..],
            &[["agent-a"], ["agent-b"], ["agent-b"]]
        );
        app.quit();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_discards_partial_extractions_if_the_connection_changed_during_a_failed_request() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    store
        .ingest(DEFAULT_PROJECT, &launch_note_traces())
        .unwrap();
    *model.broken_batches.lock().unwrap() = vec![1];
    model.pause_at.store(3, SeqCst);
    model.fail_extraction_at.store(3, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    model.wait_until_paused();
    // Change the connection from a separate Store to exercise the transaction's
    // recheck even when the desktop worker receives no cancellation signal.
    add_connection(
        &store,
        DEFAULT_PROJECT,
        CONNECTION,
        "Fixture",
        "replacement",
    );
    model.pause_at.store(0, SeqCst);
    let failed = wait_for_run(&mut app, &initial["run"]["id"], "failed");
    assert_eq!(failed["run"]["error"], "connection-changed");
    assert_eq!(failed["run"]["checkedTraces"], 0);

    add_connection(&store, DEFAULT_PROJECT, CONNECTION, "Fixture", "fixture");
    let retry = app.request("recap.run", json!({}));
    let done = wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(done["run"]["analyzedTraces"], 2);
    assert_eq!(model.batches()[3], ["agent-a", "agent-b"]);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_rejects_duplicate_drafts_without_repeating_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    store
        .ingest(DEFAULT_PROJECT, &launch_note_traces())
        .unwrap();
    model.duplicate_draft.store(true, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let failed = wait_for_run(&mut app, &initial["run"]["id"], "failed");
    assert_eq!(failed["run"]["error"], "invalid-response");
    assert_eq!(model.compositions.load(SeqCst), 1);
    assert!(list(&mut app, DEFAULT_PROJECT, "pending").is_empty());

    let retry = app.request("recap.run", json!({}));
    let done = wait_for_run(&mut app, &retry["id"], "succeeded");
    assert_eq!(done["run"]["cardsCreated"], 2);
    assert_eq!(model.batches().len(), 1);
    assert_eq!(model.compositions.load(SeqCst), 2);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_retries_a_truncated_deepseek_item_with_max_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    add_connection(
        &store,
        DEFAULT_PROJECT,
        CONNECTION,
        "Fixture",
        "deepseek-flash",
    );
    store
        .ingest(
            DEFAULT_PROJECT,
            &[record("first", "SDK", "Summarize the report.", false)],
        )
        .unwrap();
    model.truncate_batches.store(true, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let done = wait_for_run(&mut app, &initial["run"]["id"], "succeeded");
    assert_eq!(done["run"]["analyzedTraces"], 1);
    assert_eq!(model.batches(), [["first"], ["first"]]);
    app.quit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recap_splits_anthropic_requests_when_the_model_reports_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let (store, model) = setup(dir.path()).await;
    let mut provider = store
        .resource(DEFAULT_PROJECT, "llm-connections", CONNECTION)
        .unwrap()
        .unwrap();
    provider["format"] = json!("anthropic");
    store.configure_provider(DEFAULT_PROJECT, provider).unwrap();
    store
        .ingest(DEFAULT_PROJECT, &multi_draft_traces())
        .unwrap();
    model.truncate_batches.store(true, SeqCst);
    let mut app = Desktop::launch(dir.path());
    let initial = app.request("recap.configure", json!({"providerId":CONNECTION}));
    let result = app.wait_for("recap.state", |state| {
        matches!(
            state["run"]["status"].as_str(),
            Some("failed" | "succeeded")
        )
    });
    assert_eq!(result["run"]["id"], initial["run"]["id"]);
    assert_eq!(result["run"]["status"], "succeeded", "{result}");
    assert_eq!(result["run"]["checkedTraces"], 12);
    assert_eq!(result["run"]["cardsCreated"], 4);
    assert_eq!(model.batches()[0].len(), 8);
    let mut extracted = model
        .batches()
        .into_iter()
        .filter(|batch| batch.len() <= 2)
        .flatten()
        .collect::<Vec<_>>();
    extracted.sort();
    let mut traces = multi_draft_traces()
        .into_iter()
        .map(|record| record.trace.id)
        .collect::<Vec<_>>();
    traces.sort();
    assert_eq!(extracted, traces);
    assert!(model.compositions.load(SeqCst) > 4);
    app.quit();
}
