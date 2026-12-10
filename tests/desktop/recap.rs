use super::Desktop;
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use base64::{Engine, engine::general_purpose::STANDARD};
use confuse::{
    model::{Observation, Record, Trace, iso, now_ns, stable_id},
    store::{DEFAULT_PROJECT, Store},
};
use serde_json::{Value, json};
use std::{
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
    compositions: AtomicUsize,
    pause_at: AtomicUsize,
    entered: AtomicBool,
    malformed: AtomicBool,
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
                if trace["observations"].to_string().contains("Verification failed") {
                    item["behavior"] = json!({"key":"unchecked-claim","label":"Unchecked release claim","summary":trace["observations"][0]["status"]});
                }
                if prompt == "Make it better." || prompt == "Fix everything." {
                    item["advice"] = json!({"key": if prompt.starts_with("Make") {"success-criteria"} else {"scope"}, "reason":"Specify the output and what counts as success.","rewrite":"Rewrite the notes for customers in three bullets and list only verified changes."});
                }
                item
            }).collect();
            items.push(json!({"traceId":"other-project-trace","scenario":{"key":"launch-notes","label":"Foreign","summary":"Fabricated evidence."}}));
            json!({"items": items})
        }
        "compose" => {
            model.compositions.fetch_add(1, SeqCst);
            json!({"items": input["groups"].as_array().unwrap().iter().map(|group| {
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
            }).collect::<Vec<_>>() })
        }
        operation => panic!("unexpected model operation {operation}"),
    };
    (
        StatusCode::OK,
        Json(json!({"choices":[{"message":{"content":result.to_string()}}]})),
    )
}

async fn setup(root: &Path) -> (Store, Arc<Model>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let model = Arc::new(Model::default());
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let store = Store::open(root.join("confuse.sqlite")).unwrap();
    store.configure_provider(DEFAULT_PROJECT, json!({
        "id":CONNECTION,"name":"Recap fixture","format":"openai","model":"fixture","baseUrl":format!("http://{address}/v1/")
    })).unwrap();
    (store, model)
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

fn accept_card(card: &Value) -> Value {
    json!({"cardId":card["id"],"decision":"accept","revision":card["revision"]})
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
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 2);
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
