use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use confuse::{
    agents::{Agent, Collector, Discovery, Selection},
    api,
    model::{
        Observation, Record, Trace, TraceFilter, iso, now_ns, parse_time, stable_id, usage_total,
    },
    store::{DEFAULT_PROJECT, Store},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};
use tempfile::tempdir;
use tower::ServiceExt;

const TIME: &str = "2026-09-01T12:00:00Z";
const MEDIA_BYTES: &[u8] = b"agent media fixture";

fn seed_media(db: &Connection, id: &str, owner: Option<&str>, links: &[(&str, &str, &str)]) {
    db.execute(
        "INSERT INTO media(project,id,trace,mime,size,digest,grant,expires_ns,bytes)
         VALUES(?1,?2,?3,'image/png',?4,'fixture-digest',?5,?6,?7)",
        (
            DEFAULT_PROJECT,
            id,
            owner,
            MEDIA_BYTES.len() as i64,
            format!("upload-{id}"),
            i64::MAX,
            MEDIA_BYTES,
        ),
    )
    .unwrap();
    db.execute(
        "INSERT INTO media_read_grants(grant,project,media_id,expires_ns) VALUES(?1,?2,?3,?4)",
        (format!("read-{id}"), DEFAULT_PROJECT, id, i64::MAX),
    )
    .unwrap();
    for (trace, observation, field) in links {
        db.execute(
            "INSERT INTO media_trace_links VALUES(?1,?2,?3,?4,?5)",
            (DEFAULT_PROJECT, id, trace, observation, field),
        )
        .unwrap();
    }
}

fn assert_media_links(db: &Connection, id: &str, expected: &[(&str, &str, &str)]) {
    let mut stmt = db
        .prepare(
            "SELECT trace,observation,field FROM media_trace_links
         WHERE project=?1 AND media_id=?2 ORDER BY trace,observation,field",
        )
        .unwrap();
    let rows = stmt
        .query_map((DEFAULT_PROJECT, id), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let links: Vec<_> = rows
        .iter()
        .map(|(trace, observation, field)| (trace.as_str(), observation.as_str(), field.as_str()))
        .collect();
    assert_eq!(links, expected);
}

async fn assert_media_read(store: &Store, id: &str) {
    let response = api::router(store.clone())
        .oneshot(
            Request::get(format!("/media-object/read-{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "media {id}");
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap().as_ref(),
        MEDIA_BYTES
    );
}

async fn sdk_request(store: &Store, method: Method, route: &str) -> (StatusCode, Value) {
    let key = store.create_key(DEFAULT_PROJECT, "sdk").unwrap();
    let auth = STANDARD.encode(format!("{}:{}", key.public_key, key.secret_key));
    let reply = api::router(store.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/api/public/{route}"))
                .header("authorization", format!("Basic {auth}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = reply.status();
    let body = to_bytes(reply.into_body(), 8192).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

fn seed_dataset_source(store: &Store, trace: &str, observation: &str) -> Value {
    let dataset = store
        .put_resource(
            DEFAULT_PROJECT,
            "datasets",
            json!({"name":"Observation sources"}),
        )
        .unwrap();
    store
        .put_resource(
            DEFAULT_PROJECT,
            "dataset-items",
            json!({
                "datasetId":dataset["id"],"input":"fixture item",
                "sourceTraceId":trace,"sourceObservationId":observation,
            }),
        )
        .unwrap()
}

fn assert_dataset_source(store: &Store, db: &Path, previous: &Value, trace: &str, id: &str) {
    let item_id = previous["id"].as_str().unwrap();
    let current = store
        .resource(DEFAULT_PROJECT, "dataset-items", item_id)
        .unwrap()
        .unwrap();
    let mut expected = previous.clone();
    expected["sourceTraceId"] = json!(trace);
    expected["sourceObservationId"] = json!(id);
    assert_eq!(current, expected);
    let conn = Connection::open(db).unwrap();
    let mut history = conn
        .prepare("SELECT data FROM dataset_item_history WHERE project=?1 AND item=?2")
        .unwrap();
    let versions = history
        .query_map((DEFAULT_PROJECT, item_id), |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&versions[0]).unwrap(),
        expected
    );
}

fn lines(path: &Path, data: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for value in data {
        writeln!(file, "{value}").unwrap();
    }
}

fn pi(id: &str, parent: Option<&str>, role: &str, content: &str, usage: Value) -> Value {
    json!({"type":"message","id":id,"parentId":parent,"timestamp":TIME,"message":{"role":role,"content":content,"model":"fixture","usage":usage}})
}

#[test]
fn pi_discovery_uses_package_identity_without_launching_executable() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let bin = home.join("bin");
    let manager = home.join("fnm");
    let bundle = manager.join("lib/node_modules/@earendil-works/pi-coding-agent");
    let executable = bundle.join("dist/bundle/cli.js");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::write(
        bundle.join("package.json"),
        r#"{"name":"@earendil-works/pi-coding-agent","version":"1.6.0"}"#,
    )
    .unwrap();
    fs::write(&executable, "not run").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let collision = bin.join("pi");
    fs::write(&collision, "same name").unwrap();
    fs::set_permissions(&collision, fs::Permissions::from_mode(0o755)).unwrap();
    let resolved = manager.join("pi");
    symlink(executable, &resolved).unwrap();
    let configured = home.join("pi-archive");
    fs::create_dir_all(home.join(".pi/agent")).unwrap();
    fs::create_dir(&configured).unwrap();
    fs::write(
        home.join(".pi/agent/settings.json"),
        json!({"sessionDir":configured}).to_string(),
    )
    .unwrap();
    let result = Discovery {
        home: home.to_owned(),
        bin_dirs: vec![bin, manager],
        applications: vec![],
    }
    .find(Agent::Pi);
    assert_eq!(result.executable.as_deref(), Some(resolved.as_path()));
    assert_eq!(result.version.as_deref(), Some("1.6.0"));
    assert_eq!(result.root, configured);
    assert!(result.root_readable);
}

#[test]
fn pi_history_is_optional_and_relaunch_reads_only_committed_delta() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("agent");
    let file = root.join("work/session.jsonl");
    lines(
        &file,
        &[
            json!({"type":"session","id":"session-a","version":3}),
            pi("old", None, "user", "historical", Value::Null),
        ],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            DEFAULT_PROJECT,
            &[Selection {
                agent: Agent::Pi,
                root: root.clone(),
                history: false,
            }],
        )
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
            .unwrap()
            .1,
        0
    );
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 1);
    store.mark_notifications_read(DEFAULT_PROJECT).unwrap();
    drop(collector);
    drop(store);

    lines(
        &file,
        &[
            pi("a", Some("old"), "user", "new input", Value::Null),
            pi(
                "b",
                Some("a"),
                "assistant",
                "new output",
                json!({"input":10,"output":2}),
            ),
            pi(
                "c",
                Some("a"),
                "assistant",
                "alternate output",
                json!({"input":10,"output":3}),
            ),
        ],
    );
    let partial = pi("d", Some("b"), "toolResult", "tool output", Value::Null).to_string();
    let split = partial.len() / 2;
    let mut writer = OpenOptions::new().append(true).open(&file).unwrap();
    writer.write_all(&partial.as_bytes()[..split]).unwrap();
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .observations(DEFAULT_PROJECT, None, None, 20, 0)
            .unwrap()
            .1,
        3
    );
    writer.write_all(&partial.as_bytes()[split..]).unwrap();
    writer.write_all(b"\n").unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (events, count) = store
        .observations(DEFAULT_PROJECT, None, None, 20, 0)
        .unwrap();
    assert_eq!(count, 4);
    assert_eq!(
        events
            .iter()
            .filter_map(|row| usage_total(&row.usage))
            .sum::<i64>(),
        25
    );
    let user = events
        .iter()
        .find(|row| row.input == "new input" && row.kind == "EVENT")
        .unwrap();
    assert!(
        events
            .iter()
            .filter(|row| row.kind == "GENERATION")
            .all(|row| row.parent_id.as_deref() == Some(&user.id))
    );
    assert_eq!(
        store
            .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
            .unwrap()
            .1,
        1
    );
    assert_eq!(
        store.notifications(DEFAULT_PROJECT).unwrap()[0]["read"],
        true
    );
}

#[test]
fn current_agent_records_use_the_shared_trace_model() {
    let temp = tempdir().unwrap();
    let cases = [
        (
            Agent::KimiCode,
            "sessions/project/session/agents/main/wire.jsonl",
            false,
            vec![
                json!({"timestamp":TIME,"message":{"type":"TurnBegin","payload":{"user_input":"hello"}}}),
                json!({"timestamp":TIME,"message":{"type":"ContentPart","payload":{"type":"text","text":"world"}}}),
                json!({"timestamp":TIME,"message":{"type":"StatusUpdate","payload":{"token_usage":{"input_other":5,"output":4}}}}),
                json!({"timestamp":TIME,"message":{"type":"StepEnd","payload":{}}}),
                json!({"timestamp":TIME,"message":{"type":"ToolCall","payload":{"tool_call_id":"legacy","name":"read"}}}),
                json!({"timestamp":TIME,"message":{"type":"ToolResult","payload":{"tool_call_id":"legacy","result":"wrapped result"}}}),
            ],
        ),
        (
            Agent::Codex,
            "archived_sessions/rollout-2026-session.jsonl.zst",
            true,
            vec![
                json!({"type":"session_meta","timestamp":TIME,"payload":{"id":"codex-fixture"}}),
                json!({"type":"turn_context","timestamp":TIME,"payload":{"turn_id":"turn","model":"fixture"}}),
                json!({"type":"response_item","timestamp":TIME,"payload":{"role":"user","type":"message","content":[{"type":"input_text","text":"hello"}]}}),
                json!({"type":"response_item","timestamp":TIME,"payload":{"role":"assistant","type":"message","content":[{"type":"output_text","text":"world"}]}}),
                json!({"type":"event_msg","timestamp":TIME,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":5,"output_tokens":4}}}}),
            ],
        ),
        (
            Agent::ClaudeCode,
            "projects/work/claude.jsonl",
            false,
            vec![
                json!({"type":"user","sessionId":"claude-fixture","uuid":"prompt","timestamp":TIME,"message":{"role":"user","content":"hello"}}),
                json!({"type":"assistant","sessionId":"claude-fixture","uuid":"reply","parentUuid":"prompt","timestamp":TIME,
                "message":{"role":"assistant","id":"model-call","model":"fixture","content":[{"type":"text","text":"world"}],
                "usage":{"input_tokens":5,"output_tokens":4,"cache_read_input_tokens":3}}}),
            ],
        ),
        (
            Agent::DeepSeekHarness,
            "sessions/work/session-dsh/session.v4.jsonl.zstd",
            true,
            vec![
                json!({"type":"session","id":"dsh-fixture","version":4,"createdAt":TIME}),
                json!({"type":"turn/start","seq":0,"time":TIME,"data":{"turn":1}}),
                json!({"type":"user/message","seq":1,"time":TIME,"data":{"content":[{"type":"text","text":"hello"}]}}),
                json!({"type":"assistant/message","seq":2,"time":TIME,"data":{"message":{"source":{"model":"fixture"},"content":[{"type":"text","text":"world"}]},
                "turn":1,"usage":{"inputTokens":5,"outputTokens":4}}}),
            ],
        ),
    ];
    let store = Store::memory().unwrap();
    let collector = Collector::new(store.clone());
    for (agent, relative, compressed, data) in cases {
        let root = temp.path().join(agent.id());
        let file = root.join(relative);
        if compressed {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let mut blob = String::new();
            for row in data {
                blob.push_str(&row.to_string());
                blob.push('\n');
            }
            fs::write(&file, zstd::stream::encode_all(blob.as_bytes(), 1).unwrap()).unwrap();
        } else {
            lines(&file, &data);
        }
        collector
            .select(
                DEFAULT_PROJECT,
                &[Selection {
                    agent,
                    root,
                    history: true,
                }],
            )
            .unwrap();
    }
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    for kind in [
        Agent::KimiCode,
        Agent::Codex,
        Agent::ClaudeCode,
        Agent::DeepSeekHarness,
    ] {
        let (traces, total) = store
            .traces(
                DEFAULT_PROJECT,
                &TraceFilter {
                    source: Some(kind.label()),
                    ..Default::default()
                },
                10,
                0,
            )
            .unwrap();
        assert_eq!(total, 1, "{kind:?}");
        let (events, count) = store
            .observations(DEFAULT_PROJECT, Some(&traces[0].id), None, 20, 0)
            .unwrap();
        assert!(count >= 2);
        if kind == Agent::KimiCode {
            let call = events.iter().find(|row| row.name == "read").unwrap();
            let result = events
                .iter()
                .find(|row| row.output == "wrapped result")
                .unwrap();
            assert_eq!((call.id.len(), result.id.len()), (32, 32));
            assert_eq!(result.parent_id.as_ref(), Some(&call.id));
        }
        assert!(
            events.iter().any(|row| row.kind == "GENERATION"
                && !row.input.is_null()
                && !row.output.is_null())
        );
        assert_eq!(
            events
                .iter()
                .filter_map(|row| usage_total(&row.usage))
                .sum::<i64>(),
            9,
            "{kind:?}"
        );
    }
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 4);
}

#[test]
fn kimi_wire_history_replays_exhausted_cursors_and_resumes_an_open_step() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("kimi");
    let session = root.join("sessions/wm_fixture/session_fixture");
    let wire = session.join("agents/main/wire.jsonl");
    let at = 1_787_140_800_000_i64;
    let loop_event = |time, event: Value| json!({"type":"context.append_loop_event","time":time,"agentId":"main","event":event});
    let tokens = json!({"inputOther":5,"inputCacheRead":3,"inputCacheCreation":2,"output":4});
    lines(
        &wire,
        &[
            json!({"type":"metadata","protocol_version":"1.5"}),
            json!({"type":"agent.message.appended","time":at,"message":{
                "message":{"role":"user","content":[{"type":"text","text":"hello"}]},
                "meta":{"promptId":"prompt","userMessageId":"user"}}}),
            json!({"type":"agent.turn.started","time":at,"turnId":"turn"}),
            json!({"type":"turn.prompt","time":at,"turnId":"turn","promptId":"prompt",
                "input":[{"type":"text","text":"hello"}]}),
            json!({"type":"context.append_message","time":at,"message":{
                "role":"user","content":[{"type":"text","text":"injected context"}],
                "origin":{"kind":"system"}}}),
            loop_event(
                at + 1,
                json!({"type":"step.begin","step":1,"turnId":"loop-turn","uuid":"step"}),
            ),
            json!({"type":"llm.request","time":at+2,"kind":"loop","model":"fixture-model"}),
            json!({"type":"usage.record","time":at+3,"usageScope":"turn","usage":tokens,"model":"fixture-model"}),
            loop_event(
                at + 4,
                json!({"type":"content.part","turnId":"loop-turn","stepUuid":"step",
                "part":{"type":"think","think":"private reasoning"}}),
            ),
            loop_event(
                at + 5,
                json!({"type":"content.part","turnId":"loop-turn","stepUuid":"step",
                "part":{"type":"text","text":"hel"}}),
            ),
            loop_event(
                at + 6,
                json!({"type":"tool.call","turnId":"loop-turn","stepUuid":"step",
                "uuid":"call","toolCallId":"link","name":"read","args":{"path":"fixture.txt"}}),
            ),
        ],
    );
    lines(
        &session.join("agents/agent-0/wire.jsonl"),
        &[
            json!({"type":"metadata","protocol_version":"1.5"}),
            json!({"type":"turn.prompt","time":at,"turnId":"turn","promptId":"prompt",
                "input":[{"type":"text","text":"sub-agent prompt"}]}),
        ],
    );
    let other_project;
    {
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store.clone());
        other_project = store.create_project("Without history").unwrap().id;
        for project in [DEFAULT_PROJECT, &other_project] {
            collector
                .select(
                    project,
                    &[Selection {
                        agent: Agent::KimiCode,
                        root: root.clone(),
                        history: false,
                    }],
                )
                .unwrap();
            collector.update(project).unwrap();
            assert_eq!(
                store
                    .traces(project, &TraceFilter::default(), 10, 0)
                    .unwrap()
                    .1,
                0
            );
        }
    }
    let legacy = Connection::open(&db).unwrap();
    legacy.execute("UPDATE agent_sources SET selection=json_set(selection,'$.history',json('true')) WHERE project=?1", [DEFAULT_PROJECT]).unwrap();
    legacy.execute("UPDATE agent_cursors SET data=json_remove(data,'$.kimi_history_version','$.session.kimi_wire')", []).unwrap();
    drop(legacy);
    let trace_id;
    let generation_id;
    {
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store.clone());
        collector.update(DEFAULT_PROJECT).unwrap();
        collector.update(&other_project).unwrap();
        let (traces, count) = store
            .traces(DEFAULT_PROJECT, &TraceFilter::default(), 10, 0)
            .unwrap();
        assert_eq!(count, 2);
        assert!(traces.iter().all(|trace| trace.session_id.as_deref()
            == Some("kimi-code:sessions/wm_fixture/session_fixture")));
        let trace = traces
            .iter()
            .find(|trace| trace.input[0]["text"] == "hello")
            .unwrap();
        trace_id = trace.id.clone();
        let (rows, count) = store
            .observations(DEFAULT_PROJECT, Some(&trace_id), Some("GENERATION"), 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        generation_id = rows[0].id.clone();
        assert_eq!(rows[0].output, "hel");
        assert_eq!(usage_total(&rows[0].usage), Some(14));
        assert_eq!(
            store
                .traces(&other_project, &TraceFilter::default(), 10, 0)
                .unwrap()
                .1,
            0
        );
        let notifications = store.notifications(DEFAULT_PROJECT).unwrap();
        assert_eq!(notifications.len(), 2);
        assert!(
            notifications
                .iter()
                .any(|row| row["message"] == "Connected · 2 files · 5 records imported")
        );
    }
    lines(
        &wire,
        &[
            loop_event(
                at + 7,
                json!({"type":"tool.result","parentUuid":"call","toolCallId":"link",
                "result":{"output":"file data","isError":true}}),
            ),
            loop_event(
                at + 8,
                json!({"type":"content.part","turnId":"loop-turn","stepUuid":"step",
                "part":{"type":"text","text":"lo"}}),
            ),
            loop_event(
                at + 9,
                json!({"type":"step.end","turnId":"loop-turn","uuid":"step",
                "messageId":"answer","usage":tokens}),
            ),
            json!({"type":"agent.message.appended","time":at+10,"message":{
                "message":{"role":"assistant","content":[{"type":"text","text":"hello"}]},
                "meta":{"messageId":"answer","usage":tokens,"model":{"model":"fixture-model"}}}}),
            json!({"type":"agent.message.appended","time":at+11,"message":{
                "message":{"role":"tool","toolCallId":"link","content":[{"type":"text","text":"file data"}]}}}),
            json!({"type":"agent.turn.ended","time":at+12,"turnId":"turn"}),
            json!({"type":"turn.ended","time":at+12,"turnId":"loop-turn"}),
        ],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (rows, count) = store
        .observations(DEFAULT_PROJECT, Some(&trace_id), None, 10, 0)
        .unwrap();
    assert_eq!(count, 4);
    let generation = rows.iter().find(|row| row.id == generation_id).unwrap();
    assert_eq!(generation.output[0]["text"], "hello");
    assert_eq!(generation.model.as_deref(), Some("fixture-model"));
    assert_eq!(generation.usage["input_cached"], 3);
    assert_eq!(generation.usage["input_cache_write"], 2);
    assert_eq!(generation.start_ns, parse_time(&json!(at + 1)).unwrap());
    assert_eq!(
        rows.iter()
            .filter_map(|row| usage_total(&row.usage))
            .sum::<i64>(),
        14
    );
    let call = rows.iter().find(|row| row.name == "read").unwrap();
    assert_eq!(call.parent_id.as_ref(), Some(&generation.id));
    let result = rows
        .iter()
        .find(|row| row.parent_id.as_ref() == Some(&call.id))
        .unwrap();
    assert_eq!(call.input["path"], "fixture.txt");
    assert_eq!(result.output, "file data");
    assert_eq!(result.level, "ERROR");
    assert_eq!(
        store
            .trace(DEFAULT_PROJECT, &trace_id)
            .unwrap()
            .unwrap()
            .end_ns,
        parse_time(&json!(at + 12)).unwrap()
    );
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 2);

    for root in [root.join("sessions"), session, root] {
        collector
            .select(
                DEFAULT_PROJECT,
                &[Selection {
                    agent: Agent::KimiCode,
                    root,
                    history: true,
                }],
            )
            .unwrap();
        collector.update(DEFAULT_PROJECT).unwrap();
        let (traces, count) = store
            .traces(DEFAULT_PROJECT, &TraceFilter::default(), 10, 0)
            .unwrap();
        assert_eq!(count, 2);
        assert!(traces.iter().all(|trace| trace.session_id.as_deref()
            == Some("kimi-code:sessions/wm_fixture/session_fixture")));
        let (rows, _) = store
            .observations(DEFAULT_PROJECT, None, Some("GENERATION"), 10, 0)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (&rows[0].trace_id, &rows[0].id),
            (&trace_id, &generation_id)
        );
        assert_eq!(usage_total(&rows[0].usage), Some(14));
    }
}

#[tokio::test]
async fn kimi_enabling_history_keeps_one_copy_of_a_live_generation() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("kimi");
    let scope = "sessions/wm_fixture/session_fixture/agents/main/wire";
    let wire = root.join(format!("{scope}.jsonl"));
    let loop_event =
        |event: Value| json!({"type":"context.append_loop_event","time":TIME,"event":event});
    let part = |text| {
        loop_event(
            json!({"type":"content.part","turnId":"internal","stepUuid":"step",
        "part":{"type":"text","text":text}}),
        )
    };
    lines(
        &wire,
        &[
            json!({"type":"metadata","protocol_version":"1.5"}),
            json!({"type":"agent.turn.started","time":TIME,"turnId":"public"}),
            json!({"type":"turn.prompt","time":TIME,"turnId":"public","promptId":"prompt","input":"prior prompt"}),
            loop_event(json!({"type":"step.begin","turnId":"internal","uuid":"step"})),
            part("prior output, "),
        ],
    );
    // Replay commits the turn metadata before reaching the previously saved generation.
    lines(&wire, &vec![json!({"type":"ignored","time":TIME}); 256]);
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    let selection = |history| Selection {
        agent: Agent::KimiCode,
        root: root.clone(),
        history,
    };
    collector
        .select(DEFAULT_PROJECT, &[selection(false)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .observations(DEFAULT_PROJECT, None, None, 10, 0)
            .unwrap()
            .1,
        0
    );

    lines(
        &wire,
        &[
            part("live output"),
            loop_event(json!({"type":"step.end","turnId":"internal","uuid":"step",
                "messageId":"reply",
            "usage":{"inputOther":6,"output":3}})),
        ],
    );
    collector.update(DEFAULT_PROJECT).unwrap();
    let (live, count) = store
        .observations(DEFAULT_PROJECT, None, None, 10, 0)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(live[0].output, "live output");
    assert!(live[0].input.is_null());
    assert_eq!(usage_total(&live[0].usage), Some(9));

    lines(
        &wire,
        &[
            json!({"type":"agent.message.appended","time":TIME,"message":{
        "message":{"role":"assistant","content":"prior output, live output"},
        "meta":{"messageId":"reply","usage":{"inputOther":6,"output":3}}}}),
        ],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector.update(DEFAULT_PROJECT).unwrap();
    let saved = store
        .observation(DEFAULT_PROJECT, &live[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.output, "live output");
    assert_eq!(
        store
            .trace(DEFAULT_PROJECT, &saved.trace_id)
            .unwrap()
            .unwrap()
            .output,
        "live output"
    );

    collector
        .select(DEFAULT_PROJECT, &[selection(true)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (generations, count) = store
        .observations(DEFAULT_PROJECT, None, Some("GENERATION"), 10, 0)
        .unwrap();
    assert_eq!(count, 1);
    let generation = &generations[0];
    assert_eq!(generation.id, live[0].id);
    assert_eq!(
        generation.trace_id,
        stable_id(&["kimi-code", scope, "public"], 16)
    );
    assert_eq!(generation.trace_id, live[0].trace_id);
    assert_eq!(generation.output, "prior output, live output");
    assert_eq!(generation.input, "prior prompt");
    assert_eq!(usage_total(&generation.usage), Some(9));
    assert_eq!(
        store.sessions(DEFAULT_PROJECT, 10, 0).unwrap().0[0]["traceCount"],
        1
    );

    // An older live cursor could use the internal turn or save the step's mirrored message.
    let trace = store
        .trace(DEFAULT_PROJECT, &generation.trace_id)
        .unwrap()
        .unwrap();
    let internal_trace = stable_id(&["kimi-code", scope, "internal"], 16);
    let mirror_trace = stable_id(&["kimi-code", scope, "message:reply"], 16);
    let mirror_id = stable_id(&["kimi-code", scope, "message:reply"], 8);
    for (turn, event) in [
        ("internal", "step:step"),
        ("message:reply", "message:reply"),
    ] {
        let old_trace = Trace {
            id: stable_id(&["kimi-code", scope, turn], 16),
            input: Value::Null,
            ..trace.clone()
        };
        let duplicate = Observation {
            id: stable_id(&["kimi-code", scope, event], 8),
            trace_id: old_trace.id.clone(),
            ..live[0].clone()
        };
        let score = json!({
            "id":turn,"name":"test","value":1,"traceId":old_trace.id,"observationId":duplicate.id,
        });
        store
            .ingest(
                DEFAULT_PROJECT,
                &[Record {
                    trace: old_trace,
                    observation: Some(duplicate),
                    root: false,
                }],
            )
            .unwrap();
        store.put_score(DEFAULT_PROJECT, score).unwrap();
    }
    let queue_trace = stable_id(&["kimi-code", scope, "queue-only"], 16);
    store
        .ingest(
            DEFAULT_PROJECT,
            &[Record {
                trace: Trace {
                    id: queue_trace.clone(),
                    ..trace
                },
                observation: Some(Observation {
                    trace_id: queue_trace.clone(),
                    ..live[0].clone()
                }),
                root: false,
            }],
        )
        .unwrap();
    store
        .put_resource(
            DEFAULT_PROJECT,
            "annotation-items",
            json!({
                "objectType":"TRACE","objectId":queue_trace,"queueId":"fixture","status":"PENDING",
            }),
        )
        .unwrap();
    let dataset_item = seed_dataset_source(&store, &mirror_trace, &mirror_id);
    let comment = store
        .put_resource(
            DEFAULT_PROJECT,
            "comments",
            json!({
                "objectType":"OBSERVATION","objectId":mirror_id,"content":"Keep this comment",
            }),
        )
        .unwrap();
    let annotation = store.put_resource(DEFAULT_PROJECT, "annotation-items", json!({
        "objectType":"OBSERVATION","objectId":mirror_id,"queueId":"fixture","status":"PENDING",
    })).unwrap();
    drop(collector);
    drop(store);
    let conn = Connection::open(&db).unwrap();
    seed_media(&conn, "kimi-owner", Some(&internal_trace), &[]);
    seed_media(&conn, "kimi-link", None, &[(&mirror_trace, "", "input")]);
    seed_media(
        &conn,
        "kimi-moved",
        None,
        &[
            (&mirror_trace, &mirror_id, "output"),
            (&generation.trace_id, &generation.id, "output"),
        ],
    );
    conn.execute(
        "UPDATE agent_cursors SET data=json_set(json_remove(data,'$.kimi_history_version'),'$.kimi_wire_history',1)",
        [],
    ).unwrap();
    drop(conn);

    for _ in 0..2 {
        let store = Store::open(&db).unwrap();
        Collector::new(store.clone())
            .update(DEFAULT_PROJECT)
            .unwrap();
        let (rows, count) = store
            .observations(DEFAULT_PROJECT, None, Some("GENERATION"), 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(rows[0].trace_id, generation.trace_id);
        assert_eq!(usage_total(&rows[0].usage), Some(9));
        assert_eq!(
            store.sessions(DEFAULT_PROJECT, 10, 0).unwrap().0[0]["traceCount"],
            4
        );
        for trace in [&internal_trace, &mirror_trace, &queue_trace] {
            assert!(store.trace(DEFAULT_PROJECT, trace).unwrap().is_some());
        }
        for id in ["internal", "message:reply"] {
            let score = store.score(DEFAULT_PROJECT, id).unwrap().unwrap();
            assert_eq!(score["traceId"], generation.trace_id);
            assert_eq!(score["observationId"], generation.id);
        }
        assert_dataset_source(
            &store,
            &db,
            &dataset_item,
            &generation.trace_id,
            &generation.id,
        );
        for (kind, resource) in [("comments", &comment), ("annotation-items", &annotation)] {
            let mut expected = resource.clone();
            expected["objectId"] = json!(generation.id);
            assert_eq!(
                store
                    .resource(DEFAULT_PROJECT, kind, resource["id"].as_str().unwrap())
                    .unwrap(),
                Some(expected)
            );
        }
        let conn = Connection::open(&db).unwrap();
        assert_media_links(&conn, "kimi-owner", &[]);
        assert_media_links(&conn, "kimi-link", &[(&mirror_trace, "", "input")]);
        assert_media_links(
            &conn,
            "kimi-moved",
            &[(&generation.trace_id, &generation.id, "output")],
        );
        for id in ["kimi-owner", "kimi-link", "kimi-moved"] {
            assert_media_read(&store, id).await;
        }
    }
}

#[tokio::test]
async fn kimi_history_keeps_tools_with_reused_ids_and_timestamps_in_each_turn() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("kimi");
    let scope = "sessions/wm_fixture/session_fixture/agents/main/wire";
    let wire = root.join(format!("{scope}.jsonl"));
    lines(
        &wire,
        &[json!({"type":"metadata","protocol_version":"1.5"})],
    );
    let selection = |history| Selection {
        agent: Agent::KimiCode,
        root: root.clone(),
        history,
    };
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(DEFAULT_PROJECT, &[selection(false)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let cases = [("first", "first output"), ("second", "second output")];
    for (turn, output) in cases {
        lines(
            &wire,
            &[
                json!({"type":"turn.prompt","time":TIME,"turnId":turn,"promptId":turn,"input":turn}),
                json!({"type":"context.append_loop_event","time":TIME,"event":{
                    "type":"tool.call","turnId":turn,"toolCallId":"reused","name":"read","args":{"turn":turn}}}),
                json!({"type":"context.append_loop_event","time":TIME,"event":{
                    "type":"tool.result","turnId":turn,"toolCallId":"reused","result":{"output":output}}}),
            ],
        );
    }
    collector.update(DEFAULT_PROJECT).unwrap();
    let legacy = ["tool-call:reused", "tool-result:reused"]
        .map(|event| stable_id(&["kimi-code", scope, event], 8));
    let turn_id = |turn| stable_id(&["kimi-code", scope, turn], 16);
    let ids = |trace: &str| {
        legacy
            .each_ref()
            .map(|id| stable_id(&["kimi-code", "tool-observation", trace, id], 16))
    };
    for (turn, _) in cases {
        for id in ids(&turn_id(turn)) {
            store.put_score(DEFAULT_PROJECT, json!({
                "id":format!("{turn}-{id}"),"name":"tool score","value":1,"traceId":turn_id(turn),"observationId":id,
            })).unwrap();
        }
    }
    let check = |store: &Store| {
        for (turn, output) in cases {
            let trace_id = turn_id(turn);
            let [call_id, result_id] = ids(&trace_id);
            let (tools, count) = store
                .observations(DEFAULT_PROJECT, Some(&trace_id), Some("TOOL"), 10, 0)
                .unwrap();
            assert_eq!(count, 2, "tools in turn {turn}");
            let call = tools.iter().find(|obs| obs.id == call_id).unwrap();
            assert_eq!(call.input["turn"], turn);
            let result = tools.iter().find(|obs| obs.id == result_id).unwrap();
            assert_eq!(result.output, output);
            assert_eq!(result.parent_id.as_deref(), Some(call_id.as_str()));
            for id in [&call_id, &result_id] {
                let score = store
                    .score(DEFAULT_PROJECT, &format!("{turn}-{id}"))
                    .unwrap()
                    .unwrap();
                assert_eq!(score["traceId"], trace_id);
                assert_eq!(score["observationId"], *id);
            }
        }
    };
    check(&store);
    for (turn, output) in cases {
        let trace_id = turn_id(turn);
        let [call_id, result_id] = ids(&trace_id);
        let (status, row) =
            sdk_request(&store, Method::GET, &format!("observations/{result_id}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["traceId"], trace_id);
        assert_eq!(row["output"], output);
        assert_eq!(row["parentObservationId"], call_id);
        let (status, row) =
            sdk_request(&store, Method::GET, &format!("observations/{call_id}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["traceId"], trace_id);
        assert_eq!(row["input"]["turn"], turn);
    }
    collector
        .select(DEFAULT_PROJECT, &[selection(true)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    check(&store);
    drop(collector);
    drop(store);

    // A prior replay may have lost observations while leaving qualified references.
    let conn = Connection::open(&db).unwrap();
    let trace_id = turn_id("first");
    conn.execute(
        "DELETE FROM observations WHERE project=?1 AND trace=?2 AND kind='TOOL'",
        (DEFAULT_PROJECT, &trace_id),
    )
    .unwrap();
    for (id, old_id) in ids(&trace_id).into_iter().zip(&legacy) {
        conn.execute(
            "UPDATE scores SET data=json_set(data,'$.observationId',?3)
             WHERE project=?1 AND id=?2",
            (DEFAULT_PROJECT, format!("first-{id}"), old_id),
        )
        .unwrap();
    }
    conn.execute(
        "UPDATE agent_cursors SET data=json_set(data,'$.kimi_history_version',2)",
        [],
    )
    .unwrap();
    drop(conn);
    for _ in 0..2 {
        let store = Store::open(&db).unwrap();
        Collector::new(store.clone())
            .update(DEFAULT_PROJECT)
            .unwrap();
        check(&store);
    }
    let conn = Connection::open(&db).unwrap();
    let version: u8 = conn
        .query_row(
            "SELECT json_extract(data,'$.kimi_history_version') FROM agent_cursors",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, 3);
}

#[tokio::test]
async fn kimi_upgrade_rekeys_stored_tools_without_wire_files() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("legacy.sqlite");
    let legacy_call = "0123456789abcdef";
    let legacy_result = "fedcba9876543210";
    let legacy_unique = "0123456789abcdee";
    let trace = |id: &str| Trace {
        id: id.to_owned(),
        source: "Kimi Code".to_owned(),
        session_id: Some("kimi-code:fixture".to_owned()),
        metadata: json!({"agent":"kimi-code"}),
        ..Trace::default()
    };
    let entry = |turn: &str, id: &str, parent: Option<&str>| Record {
        trace: trace(turn),
        observation: Some(Observation {
            id: id.to_owned(),
            trace_id: turn.to_owned(),
            kind: "TOOL".to_owned(),
            parent_id: parent.map(str::to_owned),
            output: json!(turn),
            ..Observation::default()
        }),
        root: false,
    };
    let store = Store::open(&db).unwrap();
    store
        .ingest(
            DEFAULT_PROJECT,
            &[
                entry("first", legacy_call, None),
                entry("first", legacy_result, Some(legacy_call)),
                entry("second", legacy_call, None),
                entry("second", legacy_result, Some(legacy_call)),
                entry("first", legacy_unique, None),
            ],
        )
        .unwrap();
    for turn in ["first", "second"] {
        store.put_score(DEFAULT_PROJECT, json!({
            "id":turn,"name":"tool score","value":1,"traceId":turn,"observationId":legacy_result,
        })).unwrap();
    }
    for id in [legacy_result, legacy_unique] {
        store
            .put_resource(
                DEFAULT_PROJECT,
                "comments",
                json!({
                    "id":id,"objectId":id,"objectType":"OBSERVATION","content":id,
                }),
            )
            .unwrap();
    }
    let dataset = seed_dataset_source(&store, "second", legacy_result);
    let conn = Connection::open(&db).unwrap();
    seed_media(
        &conn,
        "kimi-legacy-tool",
        Some("first"),
        &[("second", legacy_result, "output")],
    );
    conn.execute("DELETE FROM settings WHERE key='agent:kimi:tool-ids'", [])
        .unwrap();
    drop(conn);
    drop(store);

    for _ in 0..2 {
        let store = Store::open(&db).unwrap();
        let observation_id = |trace: &str, legacy: &str| {
            stable_id(&["kimi-code", "tool-observation", trace, legacy], 16)
        };
        for turn in ["first", "second"] {
            let id = observation_id(turn, legacy_result);
            let (status, result) =
                sdk_request(&store, Method::GET, &format!("observations/{id}")).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(result["traceId"], turn);
            assert_eq!(result["output"], turn);
            assert_eq!(
                result["parentObservationId"],
                observation_id(turn, legacy_call)
            );
            let (status, qualified) = sdk_request(
                &store,
                Method::GET,
                &format!("observations/{legacy_result}?traceId={turn}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(qualified, result);
            let score = store.score(DEFAULT_PROJECT, turn).unwrap().unwrap();
            assert_eq!(score["traceId"], turn);
            assert_eq!(score["observationId"], id);
        }
        let (status, _) = sdk_request(
            &store,
            Method::GET,
            &format!("observations/{legacy_result}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, unique) = sdk_request(
            &store,
            Method::GET,
            &format!("observations/{legacy_unique}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(unique["id"], observation_id("first", legacy_unique));
        assert_eq!(
            store
                .resource(DEFAULT_PROJECT, "comments", legacy_result)
                .unwrap()
                .unwrap()["objectId"],
            legacy_result
        );
        assert_eq!(
            store
                .resource(DEFAULT_PROJECT, "comments", legacy_unique)
                .unwrap()
                .unwrap()["objectId"],
            unique["id"]
        );
        let second = observation_id("second", legacy_result);
        assert_dataset_source(&store, &db, &dataset, "second", &second);
        let conn = Connection::open(&db).unwrap();
        assert_media_links(&conn, "kimi-legacy-tool", &[("second", &second, "output")]);
        assert_media_read(&store, "kimi-legacy-tool").await;
    }
    let store = Store::open(&db).unwrap();
    assert!(store.delete_trace(DEFAULT_PROJECT, "first").unwrap());
    assert!(
        store
            .observation(DEFAULT_PROJECT, legacy_result)
            .unwrap()
            .is_none()
    );
}

#[test]
fn kimi_live_results_use_the_current_turn_or_a_verified_call_uuid() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("kimi");
    let scope = "sessions/wm_fixture/session_fixture/agents/main/wire";
    let wire = root.join(format!("{scope}.jsonl"));
    let prompt =
        |turn| json!({"type":"turn.prompt","time":TIME,"turnId":turn,"promptId":turn,"input":turn});
    let call = |turn, uuid| {
        json!({"type":"context.append_loop_event","time":TIME,"event":{
        "type":"tool.call","turnId":turn,"uuid":uuid,"toolCallId":"reuse","name":"read"}})
    };
    let result = |turn, uuid, output| {
        json!({"type":"context.append_loop_event","time":TIME,"event":{
        "type":"tool.result","turnId":turn,"parentUuid":uuid,"toolCallId":"reuse","result":{"output":output}}})
    };
    let selection = |root, history| Selection {
        agent: Agent::KimiCode,
        root,
        history,
    };
    lines(
        &wire,
        &[
            prompt("first"),
            call("loop-first", "first-call"),
            result("loop-first", "first-call", "first output"),
        ],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(DEFAULT_PROJECT, &[selection(root.clone(), true)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let tools = |store: &Store, turn| {
        let trace = stable_id(&["kimi-code", scope, turn], 16);
        store
            .observations(DEFAULT_PROJECT, Some(&trace), Some("TOOL"), 20, 0)
            .unwrap()
            .0
    };
    let first_tools = tools(&store, "first");
    let first = first_tools
        .iter()
        .find(|row| row.output == "first output")
        .unwrap();
    store.put_score(DEFAULT_PROJECT, json!({
        "id":"first-score","name":"test","value":1,"traceId":first.trace_id,"observationId":first.id,
    })).unwrap();

    // Both lines predate the switch to live-only. The cursor can learn the
    // second turn and its UUID without importing the call or its inputs.
    lines(
        &wire,
        &[prompt("second"), call("loop-second", "second-call")],
    );
    let sessions = root.join("sessions");
    collector
        .select(DEFAULT_PROJECT, &[selection(sessions.clone(), false)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert!(tools(&store, "second").is_empty());
    drop(collector);
    drop(store);

    lines(
        &wire,
        &[
            result("loop-second", "second-call", "second output"),
            json!({"type":"context.append_message","time":TIME,
            "message":{"role":"tool","toolCallId":"reuse","content":"mirror should not replace the result"}}),
        ],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector.update(DEFAULT_PROJECT).unwrap();
    let second = tools(&store, "second");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].output, "second output");
    assert!(second[0].parent_id.is_none());
    assert_ne!(second[0].id, first.id);
    assert_eq!(
        store
            .observation(DEFAULT_PROJECT, &first.id)
            .unwrap()
            .unwrap()
            .output,
        "first output"
    );
    assert_eq!(
        store
            .score(DEFAULT_PROJECT, "first-score")
            .unwrap()
            .unwrap()["observationId"],
        first.id
    );

    lines(
        &wire,
        &[result("loop-second", "first-call", "late first output")],
    );
    collector.update(DEFAULT_PROJECT).unwrap();
    let late = store
        .observation(DEFAULT_PROJECT, &first.id)
        .unwrap()
        .unwrap();
    assert_eq!(late.output, "late first output");
    assert_eq!(late.parent_id, first.parent_id);
    assert_eq!(tools(&store, "second")[0].output, "second output");

    collector
        .select(DEFAULT_PROJECT, &[selection(sessions, true)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let second_tools = tools(&store, "second");
    assert_eq!(second_tools.len(), 2);
    let replayed = second_tools
        .iter()
        .find(|row| row.id == second[0].id)
        .unwrap();
    assert_eq!(replayed.output, "second output");
    assert!(
        second_tools
            .iter()
            .any(|call| replayed.parent_id.as_ref() == Some(&call.id))
    );
}

#[test]
fn kimi_legacy_tool_results_follow_the_call_after_restart() {
    for missing_parent_entry in [false, true] {
        let temp = tempdir().unwrap();
        let db = temp.path().join("confuse.sqlite");
        let root = temp.path().join("kimi");
        let wire = root.join("sessions/wm_fixture/session_fixture/agents/main/wire.jsonl");
        let wrapped = |kind: &str, payload: Value| json!({"sessionId":"wrapped","timestamp":TIME,"message":{"type":kind,"payload":payload}});
        lines(
            &wire,
            &[
                wrapped(
                    "TurnBegin",
                    json!({"id":"first","user_input":"first prompt"}),
                ),
                wrapped("ToolCall", json!({"tool_call_id":"legacy","name":"lookup"})),
                wrapped(
                    "TurnBegin",
                    json!({"id":"second","user_input":"second prompt"}),
                ),
            ],
        );
        {
            let store = Store::open(&db).unwrap();
            let collector = Collector::new(store);
            collector
                .select(
                    DEFAULT_PROJECT,
                    &[Selection {
                        agent: Agent::KimiCode,
                        root,
                        history: true,
                    }],
                )
                .unwrap();
            collector.update(DEFAULT_PROJECT).unwrap();
        }
        if missing_parent_entry {
            Connection::open(&db)
                .unwrap()
                .execute(
                    "UPDATE agent_cursors SET data=json_remove(data,?1)",
                    [r#"$.session.entry_turns."ToolCall:legacy""#],
                )
                .unwrap();
        }
        lines(
            &wire,
            &[
                wrapped(
                    "ToolResult",
                    json!({"tool_call_id":"legacy","result":"late first result"}),
                ),
                wrapped("TextPart", json!({"text":"second answer"})),
            ],
        );
        let store = Store::open(&db).unwrap();
        Collector::new(store.clone())
            .update(DEFAULT_PROJECT)
            .unwrap();
        let first = stable_id(&["kimi-code", "wrapped", "first"], 16);
        let second = stable_id(&["kimi-code", "wrapped", "second"], 16);
        let (tools, count) = store
            .observations(DEFAULT_PROJECT, Some(&first), Some("TOOL"), 10, 0)
            .unwrap();
        assert_eq!(count, 2);
        let call = tools.iter().find(|item| item.name == "lookup").unwrap();
        let result = tools
            .iter()
            .find(|item| item.output == "late first result")
            .unwrap();
        assert_eq!(result.parent_id.as_ref(), Some(&call.id));
        let (rows, count) = store
            .observations(DEFAULT_PROJECT, Some(&second), None, 10, 0)
            .unwrap();
        assert_eq!(count, 2);
        assert!(
            rows.iter()
                .any(|row| row.output == "second answer" && row.input == "second prompt")
        );
        assert!(rows.iter().all(|row| row.kind != "TOOL"));
    }
}

#[test]
fn kimi_late_native_results_do_not_gain_mirrors_in_the_current_turn() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("kimi");
    let scope = "sessions/wm_fixture/session_fixture/agents/main/wire";
    let wire = root.join(format!("{scope}.jsonl"));
    let instruction =
        |turn| json!({"type":"turn.prompt","time":TIME,"turnId":turn,"promptId":turn,"input":turn});
    let tool_call = |turn, uuid| {
        json!({"type":"context.append_loop_event","time":TIME,"event":{
        "type":"tool.call","turnId":turn,"uuid":uuid,"toolCallId":"shared","name":"lookup"}})
    };
    let mirror = |content, meta: Value| {
        json!({"type":"agent.message.appended","time":TIME,
        "message":{"message":{"role":"tool","toolCallId":"shared","content":content},"meta":meta}})
    };
    let selection = |history| Selection {
        agent: Agent::KimiCode,
        root: root.clone(),
        history,
    };
    let trace = |turn| stable_id(&["kimi-code", scope, turn], 16);
    lines(
        &wire,
        &[json!({"type":"metadata","protocol_version":"1.5"})],
    );
    {
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store);
        collector
            .select(DEFAULT_PROJECT, &[selection(false)])
            .unwrap();
        collector.update(DEFAULT_PROJECT).unwrap();
        lines(
            &wire,
            &[
                instruction("first"),
                tool_call("loop-first", "call-first"),
                instruction("second"),
                tool_call("loop-second", "call-second"),
                json!({"type":"context.append_loop_event","time":TIME,"event":{
                    "type":"tool.result","parentUuid":"call-first","toolCallId":"shared","result":{"output":"original result"},
                }}),
            ],
        );
        collector.update(DEFAULT_PROJECT).unwrap();
    }
    lines(
        &wire,
        &[
            mirror("agent mirror of original result", Value::Null),
            json!({"type":"context.append_message","time":TIME,
               "message":{"role":"tool","toolCallId":"shared","content":"context mirror of original result"}}),
        ],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    let replay = store.create_project("Full history").unwrap().id;
    collector.select(&replay, &[selection(true)]).unwrap();
    for project in [DEFAULT_PROJECT, replay.as_str()] {
        collector.update(project).unwrap();
        let (_, count) = store
            .observations(project, None, Some("TOOL"), 10, 0)
            .unwrap();
        assert_eq!(count, 3);
        let (first, _) = store
            .observations(project, Some(&trace("first")), Some("TOOL"), 10, 0)
            .unwrap();
        let result = first
            .iter()
            .find(|row| row.output == "original result")
            .unwrap();
        let call = first.iter().find(|row| row.name == "lookup").unwrap();
        assert_eq!(result.parent_id.as_ref(), Some(&call.id));
        let (second, _) = store
            .observations(project, Some(&trace("second")), Some("TOOL"), 10, 0)
            .unwrap();
        assert_eq!(second.len(), 1);
        assert!(second[0].output.is_null());
    }
    lines(
        &wire,
        &[mirror(
            "verified second result",
            json!({"turnId":"loop-second"}),
        )],
    );
    for project in [DEFAULT_PROJECT, replay.as_str()] {
        collector.update(project).unwrap();
        let (second, _) = store
            .observations(project, Some(&trace("second")), Some("TOOL"), 10, 0)
            .unwrap();
        assert_eq!(second.len(), 2);
        let result = second
            .iter()
            .find(|row| row.output == "verified second result")
            .unwrap();
        let call = second.iter().find(|row| row.name == "lookup").unwrap();
        assert_eq!(result.parent_id.as_ref(), Some(&call.id));
    }
}

#[test]
fn kimi_tool_mirrors_are_scoped_to_their_turn() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("kimi");
    let scope = "sessions/wm_fixture/session_fixture/agents/main/wire";
    let wire = root.join(format!("{scope}.jsonl"));
    for (turn, output) in [("first", "first output"), ("second", "second output")] {
        lines(
            &wire,
            &[
                json!({"type":"turn.prompt","time":TIME,"turnId":turn,"promptId":turn,"input":turn}),
                json!({"type":"context.append_loop_event","time":TIME,"event":{
                "type":"tool.call","turnId":turn,"toolCallId":"reused","name":"read"}}),
                json!({"type":"agent.message.appended","time":TIME,"message":{
                "message":{"role":"tool","toolCallId":"reused","content":output}}}),
                json!({"type":"agent.message.appended","time":TIME,"message":{
                "message":{"role":"tool","toolCallId":"reused","content":"duplicate"}}}),
            ],
        );
    }
    let db = temp.path().join("confuse.sqlite");
    let store = Store::open(&db).unwrap();
    // The old collector could put a later output there. Only the mirror in
    // the Wire log supplies the first turn's correct result during replay.
    let trace_id = stable_id(&["kimi-code", scope, "first"], 16);
    store
        .ingest(
            DEFAULT_PROJECT,
            &[Record {
                trace: Trace {
                    id: trace_id.clone(),
                    source: "Kimi Code".to_owned(),
                    session_id: Some("kimi-code:sessions/wm_fixture/session_fixture".to_owned()),
                    metadata: json!({"agent":"kimi-code"}),
                    ..Trace::default()
                },
                observation: Some(Observation {
                    id: stable_id(&["kimi-code", scope, "tool-result:reused"], 8),
                    trace_id,
                    kind: "TOOL".to_owned(),
                    output: json!("wrong result from a later turn"),
                    ..Observation::default()
                }),
                root: false,
            }],
        )
        .unwrap();
    drop(store);
    Connection::open(&db)
        .unwrap()
        .execute("DELETE FROM settings WHERE key='agent:kimi:tool-ids'", [])
        .unwrap();
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            DEFAULT_PROJECT,
            &[Selection {
                agent: Agent::KimiCode,
                root,
                history: true,
            }],
        )
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (rows, count) = store
        .observations(DEFAULT_PROJECT, None, Some("TOOL"), 10, 0)
        .unwrap();
    assert_eq!(count, 4);
    let results: std::collections::BTreeSet<_> = rows
        .iter()
        .filter_map(|item| item.output.as_str())
        .collect();
    assert_eq!(
        results,
        ["first output", "second output"].into_iter().collect()
    );
    for result in rows.iter().filter(|item| !item.output.is_null()) {
        assert!(rows.iter().any(|call| call.trace_id == result.trace_id
            && result.parent_id.as_deref() == Some(call.id.as_str())));
    }
}

#[test]
fn kimi_ignores_unpaired_snapshots_after_a_history_gap() {
    for legacy in [false, true] {
        let temp = tempdir().unwrap();
        let db = temp.path().join("confuse.sqlite");
        let root = temp.path().join("kimi");
        let wire = root.join("sessions/wm_fixture/session_fixture/agents/main/wire.jsonl");
        let assistant = |id, content| {
            json!({"type":"agent.message.appended","time":TIME,"message":{
            "message":{"role":"assistant","content":content},"meta":{"messageId":id}}})
        };
        lines(
            &wire,
            &[
                json!({"type":"metadata","protocol_version":"1.5"}),
                json!({"type":"turn.prompt","time":TIME,"turnId":"before","promptId":"before","input":"old prompt"}),
            ],
        );
        {
            let store = Store::open(&db).unwrap();
            let collector = Collector::new(store);
            collector
                .select(
                    DEFAULT_PROJECT,
                    &[Selection {
                        agent: Agent::KimiCode,
                        root,
                        history: false,
                    }],
                )
                .unwrap();
            collector.update(DEFAULT_PROJECT).unwrap();
        }
        if legacy {
            Connection::open(&db)
                .unwrap()
                .execute(
                    "UPDATE agent_cursors SET data=json_remove(data,'$.session.kimi_wire')",
                    [],
                )
                .unwrap();
        }
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store.clone());
        lines(&wire, &[assistant("unpaired", "snapshot with old content")]);
        collector.update(DEFAULT_PROJECT).unwrap();
        assert_eq!(
            store
                .observations(DEFAULT_PROJECT, None, None, 10, 0)
                .unwrap()
                .1,
            0
        );

        lines(
            &wire,
            &[
                json!({"type":"turn.prompt","time":TIME,"turnId":"after","promptId":"after","input":"new prompt"}),
                json!({"type":"context.append_loop_event","time":TIME,"event":{
                "type":"step.begin","turnId":"after","uuid":"after-step"}}),
                json!({"type":"context.append_loop_event","time":TIME,"event":{
                "type":"step.end","turnId":"after","uuid":"after-step","messageId":"new-message"}}),
                assistant("new-message", "complete live reply"),
            ],
        );
        collector.update(DEFAULT_PROJECT).unwrap();
        let (rows, count) = store
            .observations(DEFAULT_PROJECT, None, Some("GENERATION"), 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(rows[0].input, "new prompt");
        assert_eq!(rows[0].output, "complete live reply");
    }
}

#[test]
fn kimi_switching_roots_resumes_an_open_step_with_its_imported_content() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("kimi");
    let narrow = root.join("sessions");
    let wire = narrow.join("wm_fixture/session_fixture/agents/main/wire.jsonl");
    let part = |output| {
        json!({"type":"context.append_loop_event","time":TIME,"event":{
        "type":"content.part","turnId":"internal","stepUuid":"step","part":{"type":"text","text":output}}})
    };
    lines(
        &wire,
        &[
            json!({"type":"metadata","protocol_version":"1.5"}),
            json!({"type":"turn.prompt","time":TIME,"turnId":"public","promptId":"prompt","input":"imported prompt"}),
            json!({"type":"context.append_loop_event","time":TIME,"event":{
            "type":"step.begin","turnId":"internal","uuid":"step"}}),
            part("imported prefix, "),
        ],
    );
    let selection = |root, history| Selection {
        agent: Agent::KimiCode,
        root,
        history,
    };
    let id;
    {
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store.clone());
        collector
            .select(DEFAULT_PROJECT, &[selection(root.clone(), true)])
            .unwrap();
        collector.update(DEFAULT_PROJECT).unwrap();
        let (rows, _) = store
            .observations(DEFAULT_PROJECT, None, Some("GENERATION"), 10, 0)
            .unwrap();
        id = rows[0].id.clone();
    }

    // This unread delta is before the new live-only selection's boundary.
    lines(&wire, &[part("skipped gap, ")]);
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(DEFAULT_PROJECT, &[selection(narrow, false)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    lines(&wire, &[part("live suffix")]);
    collector.update(DEFAULT_PROJECT).unwrap();
    let saved = store.observation(DEFAULT_PROJECT, &id).unwrap().unwrap();
    assert_eq!(saved.input, "imported prompt");
    assert_eq!(saved.output, "imported prefix, live suffix");

    // Select the broader root again, whose own cursor is now behind.
    collector
        .select(DEFAULT_PROJECT, &[selection(root.clone(), false)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    lines(
        &wire,
        &[
            part(" and more"),
            json!({"type":"context.append_loop_event","time":TIME,"event":{
            "type":"step.end","turnId":"internal","uuid":"step","messageId":"message-1",
            "usage":{"inputOther":6,"output":3}}}),
            json!({"type":"agent.message.appended","time":TIME,"message":{
            "message":{"role":"assistant","content":"imported prefix, skipped gap, live suffix and more"},
            "meta":{"messageId":"message-1"}}}),
        ],
    );
    collector.update(DEFAULT_PROJECT).unwrap();
    let saved = store.observation(DEFAULT_PROJECT, &id).unwrap().unwrap();
    assert_eq!(saved.input, "imported prompt");
    assert_eq!(saved.output, "imported prefix, live suffix and more");
    assert_eq!(usage_total(&saved.usage), Some(9));

    collector
        .select(DEFAULT_PROJECT, &[selection(root, true)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (rows, count) = store
        .observations(DEFAULT_PROJECT, None, Some("GENERATION"), 10, 0)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(
        rows[0].output,
        "imported prefix, skipped gap, live suffix and more"
    );
    assert_eq!(rows[0].input, "imported prompt");
    assert_eq!(usage_total(&rows[0].usage), Some(9));
}

#[test]
fn kimi_root_switch_preserves_history_imported_before_stream_scopes() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("kimi");
    let narrow = root.join("sessions");
    let session = "wm_fixture/session_fixture";
    let prior_stream = format!("{session}/agents/main/wire");
    for agent in ["main", "agent-0"] {
        lines(
            &narrow.join(format!("{session}/agents/{agent}/wire.jsonl")),
            &[
                json!({"type":"turn.prompt","time":TIME,"turnId":"turn","promptId":"prompt",
                "input":[{"type":"text","text":agent}]}),
            ],
        );
    }
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    let select = |root| {
        collector
            .select(
                DEFAULT_PROJECT,
                &[Selection {
                    agent: Agent::KimiCode,
                    root,
                    history: true,
                }],
            )
            .unwrap()
    };
    select(narrow.clone());
    let trace_id = stable_id(&["kimi-code", &prior_stream, "turn"], 16);
    store
        .ingest(
            DEFAULT_PROJECT,
            &[Record {
                trace: Trace {
                    id: trace_id.clone(),
                    name: "Kimi Code".to_owned(),
                    source: "Kimi Code".to_owned(),
                    session_id: Some(format!("kimi-code:{session}")),
                    start_ns: parse_time(&json!(TIME)).unwrap(),
                    end_ns: parse_time(&json!(TIME)).unwrap(),
                    ..Default::default()
                },
                observation: None,
                root: false,
            }],
        )
        .unwrap();
    // The old cursor used the stream path relative to the selected sessions directory.
    Connection::open(&db).unwrap().execute(
        "INSERT INTO agent_cursors(project,agent,root,stream,data) VALUES(?1,'kimi-code',?2,?3,?4)",
        (DEFAULT_PROJECT, narrow.canonicalize().unwrap().to_str().unwrap(),
            &prior_stream, json!({"session":{"turn":"turn"}}).to_string()),
    ).unwrap();

    select(root);
    collector.update(DEFAULT_PROJECT).unwrap();
    let (traces, count) = store
        .traces(DEFAULT_PROJECT, &TraceFilter::default(), 10, 0)
        .unwrap();
    assert_eq!(count, 2);
    assert!(traces.iter().any(|trace| trace.id == trace_id));
    assert!(
        traces.iter().all(
            |trace| trace.session_id.as_deref() == Some("kimi-code:wm_fixture/session_fixture")
        )
    );
}

#[test]
fn codex_turn_spans_link_tools_across_cursor_commits_and_turn_changes() {
    check_codex_tool_results_across_turns(false);
}

#[test]
fn codex_legacy_cursor_links_late_results_to_the_previous_turn() {
    check_codex_tool_results_across_turns(true);
}

fn check_codex_tool_results_across_turns(legacy_cursor: bool) {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let root = temp.path().join("codex");
    let wire = root.join("sessions/rollout-fixture.jsonl");
    let item = |payload| json!({"type":"response_item","timestamp":TIME,"payload":payload});
    let turn = |id| json!({"type":"event_msg","timestamp":TIME,"payload":{"type":"task_started","turn_id":id}});
    lines(
        &wire,
        &[
            json!({"type":"session_meta","timestamp":TIME,"payload":{"id":"codex-fixture"}}),
            turn("first"),
            item(json!({"type":"message","role":"user","content":"hello"})),
            item(
                json!({"type":"custom_tool_call","id":"explicit-id","call_id":"custom","name":"exec","input":"fixture input"}),
            ),
            item(
                json!({"type":"function_call","call_id":"function","name":"lookup","arguments":"{}"}),
            ),
        ],
    );
    {
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store);
        collector
            .select(
                DEFAULT_PROJECT,
                &[Selection {
                    agent: Agent::Codex,
                    root,
                    history: true,
                }],
            )
            .unwrap();
        collector.update(DEFAULT_PROJECT).unwrap();
    }
    if legacy_cursor {
        Connection::open(&db)
            .unwrap()
            .execute(
                "UPDATE agent_cursors
             SET data=json_remove(data,'$.session.codex_tool_ids','$.session.codex_legacy_tool_ids')
             WHERE project=?1 AND agent='codex'",
                [DEFAULT_PROJECT],
            )
            .unwrap();
    }
    lines(
        &wire,
        &[
            turn("second"),
            item(json!({"type":"message","role":"user","content":"next"})),
            item(
                json!({"type":"custom_tool_call_output","id":"result-id","call_id":"custom","output":"exec output"}),
            ),
            item(
                json!({"type":"function_call_output","call_id":"function","output":"lookup output"}),
            ),
            item(
                json!({"type":"function_call_output","call_id":"missing","output":"orphan output"}),
            ),
            item(json!({"type":"message","role":"assistant","content":"second answer"})),
        ],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (traces, count) = store
        .traces(DEFAULT_PROJECT, &TraceFilter::default(), 10, 0)
        .unwrap();
    assert_eq!(count, 2);
    for trace in traces {
        let (rows, _) = store
            .observations(DEFAULT_PROJECT, Some(&trace.id), None, 20, 0)
            .unwrap();
        let roots: Vec<_> = rows.iter().filter(|row| row.parent_id.is_none()).collect();
        assert_eq!(roots.len(), 1);
        let root = roots[0];
        assert_eq!(root.kind, "SPAN");
        assert_eq!(root.input, trace.input);
        assert_eq!(root.output, trace.output);
        if trace.input == "hello" {
            assert_eq!(rows.len(), 6);
            for (name, output) in [("exec", "exec output"), ("lookup", "lookup output")] {
                let call = rows.iter().find(|row| row.name == name).unwrap();
                let result = rows.iter().find(|row| row.output == output).unwrap();
                assert_eq!(call.parent_id.as_ref(), Some(&root.id));
                assert_eq!(result.parent_id.as_ref(), Some(&call.id));
            }
        } else {
            assert_eq!(trace.output, "second answer");
            assert_eq!(rows.len(), 4);
            assert!(
                rows.iter()
                    .filter(|row| row.id != root.id)
                    .all(|row| row.parent_id.as_ref() == Some(&root.id))
            );
        }
    }
}

#[test]
fn codex_upgrade_repairs_observations_without_original_rollouts() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("confuse.sqlite");
    let trace = Trace {
        id: "codex-trace".to_owned(),
        session_id: Some("codex:archived".to_owned()),
        source: "Codex".to_owned(),
        start_ns: 100,
        end_ns: 200,
        ..Default::default()
    };
    let observation = |id: &str, call: &str, parent: Option<&str>| Observation {
        id: id.to_owned(),
        trace_id: trace.id.clone(),
        parent_id: parent.map(str::to_owned),
        kind: "TOOL".to_owned(),
        start_ns: 110,
        metadata: json!({"toolCallId":call}),
        ..Default::default()
    };
    {
        let store = Store::open(&db).unwrap();
        let rows = [
            observation("old-call", "linked", None),
            observation("old-result", "linked", Some("wrong-id")),
            observation("unmatched-result", "missing", Some("another-wrong-id")),
        ];
        store
            .ingest(
                DEFAULT_PROJECT,
                &rows
                    .into_iter()
                    .map(|obs| Record {
                        trace: trace.clone(),
                        observation: Some(obs),
                        root: false,
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        store
            .ingest(
                DEFAULT_PROJECT,
                &[Record {
                    trace: Trace {
                        id: "sdk-trace".to_owned(),
                        source: "SDK".to_owned(),
                        ..trace.clone()
                    },
                    observation: Some(Observation {
                        id: "sdk-root".to_owned(),
                        trace_id: "sdk-trace".to_owned(),
                        ..Default::default()
                    }),
                    root: true,
                }],
            )
            .unwrap();
    }
    Connection::open(&db)
        .unwrap()
        .execute(
            "DELETE FROM settings WHERE key='agent:codex:turn-spans'",
            [],
        )
        .unwrap();
    for _ in 0..2 {
        let store = Store::open(&db).unwrap();
        let (rows, count) = store
            .observations(DEFAULT_PROJECT, Some(&trace.id), None, 10, 0)
            .unwrap();
        assert_eq!(count, 4);
        let find = |id| rows.iter().find(|row| row.id == id).unwrap();
        let span = rows.iter().find(|row| row.parent_id.is_none()).unwrap();
        assert_eq!(
            (span.kind.as_str(), span.start_ns, span.end_ns),
            ("SPAN", 100, 200)
        );
        assert_eq!(find("old-call").parent_id.as_ref(), Some(&span.id));
        assert_eq!(find("old-result").parent_id.as_deref(), Some("old-call"));
        assert_eq!(find("unmatched-result").parent_id.as_ref(), Some(&span.id));
        let (sdk, count) = store
            .observations(DEFAULT_PROJECT, Some("sdk-trace"), None, 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(sdk[0].id, "sdk-root");
        assert!(sdk[0].parent_id.is_none());
    }
}

#[test]
fn codex_upgrade_moves_previously_saved_late_results_to_the_call_trace() {
    for (version, result_end) in [(0, 350), (1, 211), (2, 211)] {
        let migrated = version != 0;
        let moved = version == 2;
        let temp = tempdir().unwrap();
        let db = temp.path().join("confuse.sqlite");
        let original = Trace {
            id: "z-original-turn".to_owned(),
            session_id: Some("codex:fixture".to_owned()),
            source: "Codex".to_owned(),
            start_ns: 100,
            end_ns: if moved { result_end } else { 200 },
            ..Default::default()
        };
        let next = Trace {
            id: "a-next-turn".to_owned(),
            start_ns: if result_end < 240 {
                result_end - 1
            } else {
                239
            },
            end_ns: 240.max(result_end),
            ..original.clone()
        };
        let span = |trace: &Trace| stable_id(&["codex", &trace.id, "turn"], 8);
        let entry =
            |trace: &Trace, id: &str, kind: &str, parent_id, start_ns, end_ns, metadata| Record {
                trace: trace.clone(),
                observation: Some(Observation {
                    id: id.to_owned(),
                    trace_id: trace.id.clone(),
                    kind: kind.to_owned(),
                    parent_id,
                    start_ns,
                    end_ns,
                    metadata,
                    ..Default::default()
                }),
                root: false,
            };
        let dataset_item;
        {
            let store = Store::open(&db).unwrap();
            let result_trace = if moved { &original } else { &next };
            let mut records = vec![
                entry(
                    &original,
                    "call",
                    "TOOL",
                    migrated.then(|| span(&original)),
                    100,
                    200,
                    json!({"toolCallId":"fixture-call"}),
                ),
                entry(
                    &next,
                    "next-message",
                    "EVENT",
                    migrated.then(|| span(&next)),
                    239,
                    240,
                    Value::Null,
                ),
                entry(
                    result_trace,
                    "saved-result",
                    "TOOL",
                    Some(if moved {
                        "call".to_owned()
                    } else if migrated {
                        span(&next)
                    } else {
                        "wrong-parent".to_owned()
                    }),
                    result_end - 1,
                    result_end,
                    if migrated {
                        json!({"toolCallId":"fixture-call","toolResult":true})
                    } else {
                        json!({"toolCallId":"fixture-call"})
                    },
                ),
            ];
            if migrated {
                for trace in [&original, &next] {
                    records.push(entry(
                        trace,
                        &span(trace),
                        "SPAN",
                        None,
                        trace.start_ns,
                        trace.end_ns,
                        Value::Null,
                    ));
                }
            }
            let other = Trace {
                id: "decoy".to_owned(),
                session_id: Some("codex:unrelated".to_owned()),
                start_ns: 204,
                end_ns: 205,
                ..next.clone()
            };
            records.push(entry(
                &other,
                "wrong-parent",
                "TOOL",
                migrated.then(|| span(&other)),
                other.start_ns,
                205,
                json!({"toolCallId":"fixture-call"}),
            ));
            if migrated {
                records.push(entry(
                    &other,
                    &span(&other),
                    "SPAN",
                    None,
                    other.start_ns,
                    other.end_ns,
                    Value::Null,
                ));
            }
            store.ingest(DEFAULT_PROJECT, &records).unwrap();
            store.put_score(DEFAULT_PROJECT, json!({
                "id":"result-score","name":"test","value":1,"traceId":result_trace.id,"observationId":"saved-result",
            })).unwrap();
            dataset_item = seed_dataset_source(&store, &result_trace.id, "saved-result");
        }
        let conn = Connection::open(&db).unwrap();
        if migrated {
            conn.execute(
                "UPDATE settings SET value=?1 WHERE key='agent:codex:turn-spans'",
                [version],
            )
            .unwrap();
        } else {
            conn.execute(
                "DELETE FROM settings WHERE key='agent:codex:turn-spans'",
                [],
            )
            .unwrap();
        }
        drop(conn);

        for _ in 0..2 {
            let store = Store::open(&db).unwrap();
            let (previous_rows, count) = store
                .observations(DEFAULT_PROJECT, Some(&original.id), None, 10, 0)
                .unwrap();
            assert_eq!(count, 3, "previous migration version: {version}");
            let result = previous_rows
                .iter()
                .find(|row| row.id == "saved-result")
                .unwrap();
            assert_eq!(result.trace_id, original.id);
            assert_eq!(result.parent_id.as_deref(), Some("call"));
            assert_eq!(result.end_ns, result_end);
            assert_dataset_source(&store, &db, &dataset_item, &original.id, &result.id);
            assert_eq!(
                previous_rows
                    .iter()
                    .find(|row| row.kind == "SPAN")
                    .unwrap()
                    .end_ns,
                result_end
            );
            let (next_rows, count) = store
                .observations(DEFAULT_PROJECT, Some(&next.id), None, 10, 0)
                .unwrap();
            assert_eq!(count, 2);
            let next_span = next_rows.iter().find(|row| row.kind == "SPAN").unwrap();
            let next_trace = store.trace(DEFAULT_PROJECT, &next.id).unwrap().unwrap();
            assert_eq!(
                (next_trace.start_ns, next_trace.end_ns),
                (239, 240),
                "version {version}"
            );
            assert_eq!((next_span.start_ns, next_span.end_ns), (239, 240));
            let sql_starts = Connection::open(&db).unwrap().query_row(
                "SELECT t.start_ns,o.start_ns FROM traces t JOIN observations o
                 ON o.project=t.project AND o.trace=t.id WHERE t.project=?1 AND t.id=?2 AND o.id=?3",
                (DEFAULT_PROJECT, &next.id, &next_span.id),
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            ).unwrap();
            assert_eq!(sql_starts, (239, 239));
            assert_eq!(
                store
                    .score(DEFAULT_PROJECT, "result-score")
                    .unwrap()
                    .unwrap()["traceId"],
                original.id
            );
        }
    }
}

#[tokio::test]
async fn codex_upgrade_prunes_only_unreferenced_empty_turns() {
    for (version, reference, owner, observation_link) in [
        (0, None, None, None),
        (3, None, None, None),
        (0, Some("comment"), None, None),
        (3, Some("comment"), None, None),
        (0, Some("queue"), None, None),
        (3, Some("legacy queue"), None, None),
        (0, Some("current dataset source"), None, None),
        (3, Some("historical dataset source"), None, None),
        (3, None, Some("empty"), None),
        (3, None, None, Some("")),
        (0, None, Some("empty"), Some("result")),
    ] {
        let temp = tempdir().unwrap();
        let db = temp.path().join("confuse.sqlite");
        let first = Trace {
            id: "first".to_owned(),
            source: "Codex".to_owned(),
            session_id: Some("codex:fixture".to_owned()),
            start_ns: 10,
            end_ns: if version == 0 { 20 } else { 31 },
            ..Default::default()
        };
        let empty = Trace {
            id: "empty".to_owned(),
            start_ns: 30,
            end_ns: 31,
            ..first.clone()
        };
        let annotated = Trace {
            id: "annotated".to_owned(),
            session_id: Some("codex:reviewed".to_owned()),
            ..empty.clone()
        };
        let root_id = |trace: &Trace| stable_id(&["codex", &trace.id, "turn"], 8);
        let entry = |trace: &Trace, observation: Observation| Record {
            trace: trace.clone(),
            observation: Some(Observation {
                trace_id: trace.id.clone(),
                ..observation
            }),
            root: false,
        };
        let result_trace = if version == 0 { &empty } else { &first };
        let mut records = vec![
            entry(
                &first,
                Observation {
                    id: "call".to_owned(),
                    kind: "TOOL".to_owned(),
                    parent_id: (version > 0).then(|| root_id(&first)),
                    metadata: json!({"toolCallId":"link"}),
                    start_ns: 10,
                    end_ns: 20,
                    ..Default::default()
                },
            ),
            entry(
                result_trace,
                Observation {
                    id: "result".to_owned(),
                    kind: "TOOL".to_owned(),
                    parent_id: Some(if version == 0 { "unresolved" } else { "call" }.to_owned()),
                    metadata: json!({"toolCallId":"link","toolResult":true}),
                    start_ns: 30,
                    end_ns: 31,
                    ..Default::default()
                },
            ),
        ];
        records.push(Record {
            trace: annotated.clone(),
            observation: None,
            root: false,
        });
        if version > 0 {
            for trace in [&first, &empty, &annotated] {
                records.push(entry(
                    trace,
                    Observation {
                        id: root_id(trace),
                        kind: "SPAN".to_owned(),
                        name: "Codex turn".to_owned(),
                        start_ns: trace.start_ns,
                        end_ns: trace.end_ns,
                        ..Default::default()
                    },
                ));
            }
        }
        {
            let store = Store::open(&db).unwrap();
            store.ingest(DEFAULT_PROJECT, &records).unwrap();
            match reference {
                Some("comment") => {
                    store.put_resource(DEFAULT_PROJECT, "comments", json!({
                        "objectType":"TRACE","objectId":empty.id,"content":"Keep the review discussion",
                    })).unwrap();
                }
                Some("queue" | "legacy queue") => {
                    let item = if reference == Some("queue") {
                        json!({"objectType":"TRACE","objectId":empty.id,"queueId":"review"})
                    } else {
                        json!({"traceId":empty.id,"queueId":"review"})
                    };
                    store
                        .put_resource(DEFAULT_PROJECT, "annotation-items", item)
                        .unwrap();
                }
                Some("current dataset source" | "historical dataset source") => {
                    let item = seed_dataset_source(&store, &empty.id, "another-observation");
                    let conn = Connection::open(&db).unwrap();
                    let item_id = item["id"].as_str().unwrap();
                    if reference == Some("current dataset source") {
                        conn.execute(
                            "UPDATE dataset_item_history SET data=json_set(data,'$.sourceTraceId',?2)
                             WHERE project='local' AND item=?1",
                            (item_id, &first.id),
                        ).unwrap();
                    } else {
                        conn.execute(
                            "UPDATE dataset_item_history SET version_ms=version_ms-1
                             WHERE project='local' AND item=?1",
                            [item_id],
                        )
                        .unwrap();
                        let mut updated = item.clone();
                        updated["sourceTraceId"] = json!(first.id);
                        store
                            .put_resource(DEFAULT_PROJECT, "dataset-items", updated)
                            .unwrap();
                    }
                }
                _ => {}
            }
            store.put_score(DEFAULT_PROJECT, json!({
                "id":"result-score","name":"test","value":1,"traceId":result_trace.id,"observationId":"result",
            })).unwrap();
            store
                .put_score(
                    DEFAULT_PROJECT,
                    json!({
                        "id":"trace-score","name":"test","value":1,"traceId":annotated.id,
                    }),
                )
                .unwrap();
        }
        let conn = Connection::open(&db).unwrap();
        let has_media = owner.is_some() || observation_link.is_some();
        if has_media {
            let links: Vec<_> = observation_link
                .into_iter()
                .map(|id| (empty.id.as_str(), id, "output"))
                .collect();
            seed_media(&conn, "codex-media", owner, &links);
        }
        conn.execute(
            "UPDATE settings SET value=?1 WHERE key='agent:codex:turn-spans'",
            [version],
        )
        .unwrap();
        drop(conn);
        let keep = reference.is_some() || has_media;
        for _ in 0..2 {
            let store = Store::open(&db).unwrap();
            let (sessions, _) = store.sessions(DEFAULT_PROJECT, 10, 0).unwrap();
            let session = sessions
                .iter()
                .find(|row| row["id"] == "codex:fixture")
                .unwrap();
            assert_eq!(
                session["traceCount"],
                if keep { 2 } else { 1 },
                "previous migration {version}, reference {reference:?}, owner {owner:?}, link {observation_link:?}"
            );
            assert_eq!(
                store.trace(DEFAULT_PROJECT, &empty.id).unwrap().is_some(),
                keep
            );
            assert!(
                store
                    .trace(DEFAULT_PROJECT, &annotated.id)
                    .unwrap()
                    .is_some()
            );
            assert!(
                store
                    .score(DEFAULT_PROJECT, "trace-score")
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                store
                    .observation(DEFAULT_PROJECT, &root_id(&empty))
                    .unwrap()
                    .is_some(),
                keep
            );
            let saved = store
                .observation(DEFAULT_PROJECT, "result")
                .unwrap()
                .unwrap();
            assert_eq!(saved.trace_id, first.id);
            assert_eq!(saved.parent_id.as_deref(), Some("call"));
            assert_eq!(
                store
                    .score(DEFAULT_PROJECT, "result-score")
                    .unwrap()
                    .unwrap()["traceId"],
                first.id
            );
            if has_media {
                let conn = Connection::open(&db).unwrap();
                let links = match observation_link {
                    Some("result") => vec![(first.id.as_str(), "result", "output")],
                    Some(id) => vec![(empty.id.as_str(), id, "output")],
                    None => Vec::new(),
                };
                assert_media_links(&conn, "codex-media", &links);
                assert_media_read(&store, "codex-media").await;
            }
        }
    }
}

fn app_fixture(
    directory: &Path,
    agent: Agent,
    identifier: &str,
    binary: &str,
    version: &str,
) -> PathBuf {
    let contents = directory.join(format!("{}.app/Contents", agent.label()));
    let executable = contents.join("MacOS").join(binary);
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    plist::to_file_xml(
        contents.join("Info.plist"),
        &[
            ("CFBundleIdentifier", identifier),
            ("CFBundleExecutable", binary),
            ("CFBundleShortVersionString", version),
        ]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>(),
    )
    .unwrap();
    fs::write(&executable, "fixture, not executed").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    executable
}

#[test]
fn antigravity_discovers_separate_bundles_and_history_roots() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let applications = home.join("Applications");
    let antigravity_root = home.join(".gemini/antigravity");
    let ide_root = home.join(".gemini/antigravity-ide");
    let cli = home.join(".local/bin/agy");
    fs::create_dir_all(cli.parent().unwrap()).unwrap();
    fs::write(&cli, "CLI fixture").unwrap();
    fs::set_permissions(cli, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(&antigravity_root).unwrap();
    let discovery = Discovery {
        home: home.to_owned(),
        bin_dirs: vec![home.join(".local/bin")],
        applications: vec![applications.clone()],
    };
    app_fixture(
        &applications,
        Agent::Antigravity,
        "com.google.antigravity",
        "Electron",
        "1.20.5",
    );
    assert!(discovery.find(Agent::Antigravity).executable.is_none());
    app_fixture(
        &applications,
        Agent::AntigravityIde,
        "com.example.other",
        "Electron",
        "2.8.0",
    );
    assert!(discovery.find(Agent::AntigravityIde).executable.is_none());
    let app = app_fixture(
        &applications,
        Agent::Antigravity,
        "com.google.antigravity",
        "Antigravity",
        "2.0.6",
    );
    let ide = app_fixture(
        &applications,
        Agent::AntigravityIde,
        "com.google.antigravity-ide",
        "Electron",
        "2.8.0",
    );
    let app_result = discovery.find(Agent::Antigravity);
    assert_eq!(app_result.executable, Some(app));
    assert_eq!(app_result.version.as_deref(), Some("2.0.6"));
    assert_eq!(app_result.root, antigravity_root);
    assert!(app_result.root_readable);
    let ide_result = discovery.find(Agent::AntigravityIde);
    assert_eq!(ide_result.executable, Some(ide));
    assert_eq!(ide_result.version.as_deref(), Some("2.8.0"));
    assert_eq!(ide_result.root, ide_root);
    assert!(!ide_result.root_readable);
    assert_eq!(discovery.scan().len(), 7);
}

const CONVERSATION: &str = "17f87502-25e7-4055-88a3-1e702490aca7";

fn antigravity_log(brain: &Path, name: &str) -> PathBuf {
    brain
        .join(CONVERSATION)
        .join(".system_generated/logs")
        .join(name)
}

fn antigravity_step(index: u64, kind: &str, time: &str, text: &str) -> Value {
    json!({
        "step_index":index,
        "source":if kind == "USER_INPUT" { "USER_EXPLICIT" } else { "MODEL" },
        "type":kind,
        "status":"DONE",
        "created_at":time,
        "content":text
    })
}

fn antigravity_fixture_media(db: &Connection, trace: &str, observation: &str) {
    db.execute(
        "INSERT INTO media(project,id,trace,mime,size,digest,grant,expires_ns,bytes)
         VALUES(?1,'fixture-media',?2,'image/png',1,'digest','fixture-grant',0,X'AB')",
        params![DEFAULT_PROJECT, trace],
    )
    .unwrap();
    db.execute(
        "INSERT INTO media_trace_links VALUES(?1,'fixture-media',?2,?3,'output')",
        params![DEFAULT_PROJECT, trace, observation],
    )
    .unwrap();
}

#[test]
fn antigravity_imports_both_sources_with_the_same_conversation_id() {
    let temp = tempdir().unwrap();
    let app = temp.path().join("antigravity");
    let ide_brain = temp.path().join("custom-ide-brain");
    let full = antigravity_log(&app.join("brain"), "transcript_full.jsonl");
    let compact = antigravity_log(&app.join("brain"), "transcript.jsonl");
    let ide_log = antigravity_log(&ide_brain, "transcript.jsonl");
    lines(
        &compact,
        &[antigravity_step(0, "USER_INPUT", TIME, "truncated copy")],
    );
    lines(
        &antigravity_log(&app.join("brain"), "debug.jsonl"),
        &[antigravity_step(99, "USER_INPUT", TIME, "unrelated JSONL")],
    );
    let mut reply = antigravity_step(1, "PLANNER_RESPONSE", TIME, "full reply");
    reply["model"] = json!("gemini-fixture");
    reply["input_tokens"] = json!(12);
    reply["output_tokens"] = json!(4);
    reply["cache_read_tokens"] = json!(30);
    reply["tool_calls"] = json!([{"name":"list_directory","args":{"path":"fixture"}}]);
    reply["thinking"] = json!("private fixture reasoning");
    lines(
        &full,
        &[
            antigravity_step(0, "USER_INPUT", TIME, "app prompt"),
            reply,
            antigravity_step(2, "GENERIC", TIME, "listed files"),
            antigravity_step(3, "SYSTEM_MESSAGE", TIME, "system fixture"),
        ],
    );
    lines(
        &ide_log,
        &[
            antigravity_step(0, "USER_INPUT", TIME, "IDE prompt"),
            antigravity_step(1, "PLANNER_RESPONSE", TIME, "IDE reply"),
        ],
    );
    let store = Store::memory().unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            DEFAULT_PROJECT,
            &[
                Selection {
                    agent: Agent::Antigravity,
                    root: app,
                    history: true,
                },
                Selection {
                    agent: Agent::AntigravityIde,
                    root: ide_brain,
                    history: true,
                },
            ],
        )
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (traces, count) = store
        .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
        .unwrap();
    assert_eq!(count, 2);
    for (agent, input, reply) in [
        (Agent::Antigravity, "app prompt", "full reply"),
        (Agent::AntigravityIde, "IDE prompt", "IDE reply"),
    ] {
        let trace = traces
            .iter()
            .find(|trace| trace.source == agent.label())
            .unwrap();
        assert_eq!(
            trace.session_id,
            Some(format!("{}:{CONVERSATION}", agent.id()))
        );
        assert_eq!(trace.input, input);
        assert_eq!(trace.output, reply);
        assert_eq!(Some(trace.start_ns), parse_time(&json!(TIME)));
    }
    let (observations, count) = store
        .observations(DEFAULT_PROJECT, None, None, 20, 0)
        .unwrap();
    assert_eq!(count, 5);
    let model = observations
        .iter()
        .find(|row| row.model.as_deref() == Some("gemini-fixture"))
        .unwrap();
    assert_eq!(usage_total(&model.usage), Some(16));
    assert_eq!(model.usage["input_cached"], 30);
    assert_eq!(model.metadata["toolCalls"][0]["name"], "list_directory");
    assert!(
        !model
            .metadata
            .to_string()
            .contains("private fixture reasoning")
    );
    assert!(
        observations
            .iter()
            .any(|row| row.kind == "TOOL" && row.output == "listed files")
    );
    assert_eq!(store.notifications(DEFAULT_PROJECT).unwrap().len(), 2);
    let other = store.create_project("Other").unwrap();
    collector.update(&other.id).unwrap();
    assert_eq!(
        store
            .traces(&other.id, &TraceFilter::default(), 20, 0)
            .unwrap()
            .1,
        0
    );
}

#[test]
fn antigravity_history_opt_out_survives_transcript_rewrites_and_restart() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity");
    let transcript = antigravity_log(&root.join("brain"), "transcript.jsonl");
    let old = antigravity_step(0, "USER_INPUT", TIME, "old prompt");
    lines(&transcript, std::slice::from_ref(&old));
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            DEFAULT_PROJECT,
            &[Selection {
                agent: Agent::Antigravity,
                root,
                history: false,
            }],
        )
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .observations(DEFAULT_PROJECT, None, None, 20, 0)
            .unwrap()
            .1,
        0
    );

    let new_time = iso(now_ns() + 1_000_000_000);
    let prompt = antigravity_step(10, "USER_INPUT", &new_time, "new prompt");
    let mut reply = antigravity_step(11, "PLANNER_RESPONSE", &new_time, "original reply");
    reply["input_tokens"] = json!(8);
    reply["output_tokens"] = json!(2);
    let mut tool = antigravity_step(12, "GENERIC", &new_time, "running tool");
    tool["status"] = json!("RUNNING");
    lines(&transcript, &[prompt, reply.clone(), tool.clone()]);
    collector.update(DEFAULT_PROJECT).unwrap();
    let (before, count) = store
        .observations(DEFAULT_PROJECT, None, None, 20, 0)
        .unwrap();
    assert_eq!(count, 2);
    let original = before.iter().find(|row| row.kind == "GENERATION").unwrap();
    drop(collector);
    drop(store);

    reply["content"] = json!("updated reply");
    tool["content"] = json!("completed tool");
    tool["status"] = json!("DONE");
    fs::write(&transcript, format!("{old}\n{reply}\n{tool}\n")).unwrap();
    let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
    let later = antigravity_step(13, "PLANNER_RESPONSE", &new_time, "later reply").to_string();
    let split = later.len() / 2;
    file.write_all(&later.as_bytes()[..split]).unwrap();
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .observations(DEFAULT_PROJECT, None, None, 20, 0)
            .unwrap()
            .1,
        3
    );
    assert_eq!(
        store
            .trace(DEFAULT_PROJECT, &original.trace_id)
            .unwrap()
            .unwrap()
            .output,
        "original reply"
    );

    file.write_all(&later.as_bytes()[split..]).unwrap();
    file.write_all(b"\n").unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (observations, count) = store
        .observations(DEFAULT_PROJECT, None, None, 20, 0)
        .unwrap();
    assert_eq!(count, 4);
    let updated = observations
        .iter()
        .find(|row| row.id == original.id)
        .unwrap();
    assert_eq!(updated.input, "new prompt");
    assert_eq!(updated.output, "updated reply");
    assert_eq!(
        observations
            .iter()
            .filter_map(|row| usage_total(&row.usage))
            .sum::<i64>(),
        10
    );
    assert_eq!(
        store
            .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
            .unwrap()
            .1,
        1
    );
    assert_eq!(
        store
            .trace(DEFAULT_PROJECT, &original.trace_id)
            .unwrap()
            .unwrap()
            .output,
        "later reply"
    );
}

#[test]
fn antigravity_imports_an_in_flight_step_after_connecting_without_history() {
    check_antigravity_connection_baseline(Agent::Antigravity, "DONE", false);
    check_antigravity_connection_baseline(Agent::AntigravityIde, "ERROR", true);
}

fn check_antigravity_connection_baseline(agent: Agent, terminal: &str, restart: bool) {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity");
    let transcript = antigravity_log(&root.join("brain"), "transcript_full.jsonl");
    let old_reply = antigravity_step(1, "PLANNER_RESPONSE", TIME, "completed before connection");
    let mut earlier_revision = old_reply.clone();
    earlier_revision["status"] = json!("RUNNING");
    let old_prompt = antigravity_step(2, "USER_INPUT", TIME, "prompt before connection");
    let mut pending = antigravity_step(3, "PLANNER_RESPONSE", TIME, "in progress");
    pending["status"] = json!("RUNNING");
    lines(
        &transcript,
        &[
            earlier_revision.clone(),
            old_reply.clone(),
            old_prompt.clone(),
            pending.clone(),
        ],
    );

    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            DEFAULT_PROJECT,
            &[Selection {
                agent,
                root,
                history: false,
            }],
        )
        .unwrap();
    assert_eq!(
        store
            .observations(DEFAULT_PROJECT, None, None, 20, 0)
            .unwrap()
            .1,
        0
    );
    pending["status"] = json!(terminal);
    pending["content"] = json!("completed after connection");
    fs::write(
        &transcript,
        format!("{earlier_revision}\n{old_reply}\n{old_prompt}\n{pending}\n"),
    )
    .unwrap();
    let (store, collector) = if restart {
        drop(collector);
        drop(store);
        let reopened = Store::open(&db).unwrap();
        (reopened.clone(), Collector::new(reopened))
    } else {
        (store, collector)
    };
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .observations(DEFAULT_PROJECT, None, None, 20, 0)
            .unwrap()
            .1,
        1
    );

    pending["output_tokens"] = json!(9);
    fs::write(
        &transcript,
        format!("{earlier_revision}\n{old_reply}\n{old_prompt}\n{pending}\n"),
    )
    .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (observations, count) = store
        .observations(DEFAULT_PROJECT, None, None, 20, 0)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(observations[0].output, "completed after connection");
    assert_eq!(usage_total(&observations[0].usage), Some(9));
    let trace = store
        .trace(DEFAULT_PROJECT, &observations[0].trace_id)
        .unwrap()
        .unwrap();
    if terminal == "ERROR" {
        assert_eq!(observations[0].level, "ERROR");
        assert!(trace.output.is_null());
    } else {
        assert_eq!(trace.output, "completed after connection");
    }
    assert!(trace.input.is_null());
}

#[test]
fn antigravity_prompt_only_snapshot_refreshes_stored_generations() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity");
    let full = antigravity_log(&root.join("brain"), "transcript_full.jsonl");
    let compact = antigravity_log(&root.join("brain"), "transcript.jsonl");
    let start = parse_time(&json!(TIME)).unwrap();
    let revised_start = start + 2_000_000_000;
    let reply_time = iso(start + 5_000_000_000);
    let prompt = antigravity_step(10, "USER_INPUT", TIME, "original prompt");
    let mut reply = antigravity_step(11, "PLANNER_RESPONSE", &reply_time, "recorded reply");
    reply["step_index"] = json!("reply-11");
    reply["output_tokens"] = json!(9);
    lines(&full, &[prompt, reply]);
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    let project = DEFAULT_PROJECT;
    collector
        .select(
            project,
            &[Selection {
                agent: Agent::Antigravity,
                root,
                history: true,
            }],
        )
        .unwrap();
    collector.update(project).unwrap();
    let original = store
        .observations(project, None, Some("GENERATION"), 10, 0)
        .unwrap()
        .0
        .pop()
        .unwrap();
    store
        .put_score(
            project,
            json!({"traceId":original.trace_id, "observationId":original.id, "name":"quality", "value":1}),
        )
        .unwrap();

    fs::remove_file(full).unwrap();
    lines(
        &compact,
        &[antigravity_step(
            10,
            "USER_INPUT",
            &iso(revised_start),
            "revised prompt",
        )],
    );
    let sql = Connection::open(&db).unwrap();
    let verify = || {
        let trace = store.trace(project, &original.trace_id).unwrap().unwrap();
        assert_eq!(trace.input, "revised prompt");
        assert_eq!(trace.output, original.output);
        assert_eq!(trace.start_ns, revised_start);
        assert_eq!(trace.public()["latency"], 3.0);
        let timestamp_before_revision = TraceFilter {
            to: Some(start + 1_000_000_000),
            ..Default::default()
        };
        assert_eq!(
            store
                .traces(project, &timestamp_before_revision, 10, 0)
                .unwrap()
                .1,
            0
        );
        let updated = store.observation(project, &original.id).unwrap().unwrap();
        assert_eq!(updated.trace_id, original.trace_id);
        assert_eq!(updated.input, trace.input);
        assert_eq!(updated.start_ns, revised_start);
        assert_eq!(updated.end_ns, original.end_ns);
        assert_eq!(updated.output, original.output);
        assert_eq!(updated.usage, original.usage);
        let indexed_start: i64 = sql
            .query_row(
                "SELECT start_ns FROM observations WHERE project=?1 AND trace=?2 AND id=?3",
                params![project, original.trace_id, original.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed_start, revised_start);
        let (scores, count) = store
            .scores(project, Some(&original.trace_id), Some("quality"), 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(scores[0]["observationId"], original.id);
    };
    collector.update(project).unwrap();
    verify();

    // An older build already saw this snapshot but left stale timing and prompt context.
    sql.execute(
        "UPDATE observations SET start_ns=?4,data=json_set(data,'$.start_ns',?4,'$.input',json(?5))
         WHERE project=?1 AND trace=?2 AND id=?3",
        params![
            project,
            original.trace_id,
            original.id,
            start,
            original.input.to_string()
        ],
    )
    .unwrap();
    sql.execute(
        "UPDATE traces SET start_ns=?3,data=json_set(data,'$.start_ns',?3,'$.end_ns',?4)
         WHERE project=?1 AND id=?2",
        params![project, original.trace_id, start, start + 20_000_000_000],
    )
    .unwrap();
    sql.execute(
        "UPDATE agent_cursors SET data=json_set(data,'$.transcript_version',6)",
        [],
    )
    .unwrap();
    collector.update(project).unwrap();
    verify();

    let mut redacted = antigravity_step(10, "USER_INPUT", &iso(revised_start), "");
    redacted["content"] = json!([{"type":"reasoning","text":"filtered fixture"}]);
    fs::write(&compact, format!("{redacted}\n")).unwrap();
    collector.update(project).unwrap();
    assert!(
        store
            .trace(project, &original.trace_id)
            .unwrap()
            .unwrap()
            .input
            .is_null()
    );
    assert!(
        store
            .observation(project, &original.id)
            .unwrap()
            .unwrap()
            .input
            .is_null()
    );
}

#[test]
fn antigravity_trace_uses_the_last_valid_reply_after_an_earlier_step_changes() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity");
    let transcript = antigravity_log(&root.join("brain"), "transcript_full.jsonl");
    let mut steps = [
        antigravity_step(0, "USER_INPUT", TIME, "first prompt"),
        antigravity_step(1, "PLANNER_RESPONSE", TIME, "earlier reply"),
        antigravity_step(3, "PLANNER_RESPONSE", TIME, "final reply"),
    ];
    lines(&transcript, &steps);
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            DEFAULT_PROJECT,
            &[Selection {
                agent: Agent::Antigravity,
                root,
                history: true,
            }],
        )
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (before, count) = store
        .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
        .unwrap();
    assert_eq!(count, 1);
    let trace_id = &before[0].id;
    assert_eq!(before[0].output, "final reply");

    steps[1]["output_tokens"] = json!(7);
    fs::remove_file(&transcript).unwrap();
    lines(&transcript, &steps);
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .trace(DEFAULT_PROJECT, trace_id)
            .unwrap()
            .unwrap()
            .output,
        "final reply"
    );
    let (rows, count) = store
        .observations(DEFAULT_PROJECT, Some(trace_id), None, 20, 0)
        .unwrap();
    assert_eq!(count, 3);
    let earlier = rows
        .iter()
        .find(|row| row.output == "earlier reply")
        .unwrap();
    assert_eq!(usage_total(&earlier.usage), Some(7));

    // Simulate upgrading a cursor that already stored an earlier reply as the trace output.
    let legacy = rusqlite::Connection::open(&db).unwrap();
    legacy
        .execute(
            "UPDATE agent_cursors SET data=json_remove(data,'$.transcript_version')",
            [],
        )
        .unwrap();
    legacy
        .execute(
            "UPDATE traces SET data=json_set(data,'$.output','earlier reply')",
            [],
        )
        .unwrap();
    drop(legacy);
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .trace(DEFAULT_PROJECT, trace_id)
            .unwrap()
            .unwrap()
            .output,
        "final reply"
    );

    let mut failed = antigravity_step(5, "PLANNER_RESPONSE", TIME, "failed reply");
    failed["status"] = json!("ERROR");
    lines(
        &transcript,
        &[antigravity_step(4, "PLANNER_RESPONSE", TIME, " "), failed],
    );
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(
        store
            .trace(DEFAULT_PROJECT, trace_id)
            .unwrap()
            .unwrap()
            .output,
        "final reply"
    );
}

#[test]
fn antigravity_clears_the_trace_output_when_the_only_valid_reply_fails() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity");
    let transcript = antigravity_log(&root.join("brain"), "transcript.jsonl");
    let prompt = antigravity_step(0, "USER_INPUT", TIME, "prompt");
    let mut earlier = antigravity_step(2, "PLANNER_RESPONSE", TIME, "earlier reply");
    let mut final_reply = antigravity_step(10, "PLANNER_RESPONSE", TIME, "final reply");
    final_reply["step_index"] = json!("10");
    lines(
        &transcript,
        &[prompt.clone(), final_reply.clone(), earlier.clone()],
    );
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            DEFAULT_PROJECT,
            &[Selection {
                agent: Agent::Antigravity,
                root,
                history: true,
            }],
        )
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (traces, count) = store
        .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
        .unwrap();
    assert_eq!(count, 1);
    let trace_id = &traces[0].id;
    let output = || {
        store
            .trace(DEFAULT_PROJECT, trace_id)
            .unwrap()
            .unwrap()
            .output
    };
    assert_eq!(output(), "final reply");

    earlier["content"] = json!("updated earlier reply");
    fs::write(&transcript, format!("{earlier}\n")).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(output(), "final reply");

    let mut unrelated = antigravity_step(11, "PLANNER_RESPONSE", TIME, "another failure");
    unrelated["status"] = json!("ERROR");
    fs::write(&transcript, format!("{prompt}\n{unrelated}\n")).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(output(), "final reply");

    final_reply["status"] = json!("ERROR");
    fs::write(&transcript, format!("{final_reply}\n")).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(output(), "updated earlier reply");

    earlier["status"] = json!("ERROR");
    fs::write(&transcript, format!("{prompt}\n{earlier}\n{final_reply}")).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert_eq!(output(), "updated earlier reply");
    writeln!(OpenOptions::new().append(true).open(&transcript).unwrap()).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert!(output().is_null());
    let (observations, _) = store
        .observations(DEFAULT_PROJECT, Some(trace_id), Some("GENERATION"), 20, 0)
        .unwrap();
    assert!(observations.iter().all(|row| row.level == "ERROR"));

    // Old cursors may already have persisted the failed observations and the stale trace output.
    let legacy = Connection::open(&db).unwrap();
    legacy
        .execute(
            "UPDATE traces SET data=json_set(data,'$.output','stale reply')",
            [],
        )
        .unwrap();
    legacy
        .execute(
            "UPDATE agent_cursors SET data=json_remove(data,'$.transcript_version')",
            [],
        )
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    assert!(output().is_null());
}

#[test]
fn antigravity_backfill_moves_observations_to_the_imported_prompt_after_restart() {
    check_antigravity_backfill(false);
}

#[test]
fn antigravity_backfill_clears_moved_reply_from_trace_retained_by_its_score() {
    check_antigravity_backfill(true);
}

fn check_antigravity_backfill(retain_with_trace_score: bool) {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity-ide");
    let transcript = antigravity_log(&root.join("brain"), "transcript.jsonl");
    let prompt = antigravity_step(10, "USER_INPUT", TIME, "old prompt");
    lines(&transcript, std::slice::from_ref(&prompt));
    let mut selection = Selection {
        agent: Agent::AntigravityIde,
        root,
        history: false,
    };
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(DEFAULT_PROJECT, std::slice::from_ref(&selection))
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let new_time = iso(now_ns() + 1_000_000_000);
    lines(
        &transcript,
        &[
            antigravity_step(11, "GENERIC", &new_time, "tool outcome"),
            antigravity_step(12, "PLANNER_RESPONSE", &new_time, "live reply"),
            antigravity_step(20, "USER_INPUT", &new_time, "next prompt"),
            antigravity_step(21, "PLANNER_RESPONSE", &new_time, "next reply"),
        ],
    );
    collector.update(DEFAULT_PROJECT).unwrap();
    let (before, count) = store
        .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
        .unwrap();
    assert_eq!(count, 2);
    let orphan = before
        .iter()
        .find(|trace| trace.output == "live reply")
        .unwrap();
    assert!(orphan.input.is_null());
    let (live_observations, count) = store
        .observations(DEFAULT_PROJECT, Some(&orphan.id), None, 20, 0)
        .unwrap();
    assert_eq!(count, 2);
    let scored = live_observations
        .iter()
        .find(|row| row.kind == "GENERATION")
        .unwrap();
    store
        .put_score(
            DEFAULT_PROJECT,
            json!({"id":"reply-score", "traceId":orphan.id,
        "observationId":scored.id, "name":"quality", "value":1}),
        )
        .unwrap();
    if retain_with_trace_score {
        store
            .put_score(
                DEFAULT_PROJECT,
                json!({"id":"trace-score","traceId":orphan.id,"name":"review","value":0.5}),
            )
            .unwrap();
    }
    let dataset = store
        .put_resource(
            DEFAULT_PROJECT,
            "datasets",
            json!({"name":"Backfill fixture"}),
        )
        .unwrap();
    let item = store
        .put_resource(
            DEFAULT_PROJECT,
            "dataset-items",
            json!({"datasetId":dataset["id"],
        "input":"Saved input", "sourceTraceId":orphan.id, "sourceObservationId":scored.id}),
        )
        .unwrap();
    let item_id = item["id"].as_str().unwrap();
    let media = Connection::open(&db).unwrap();
    antigravity_fixture_media(&media, &orphan.id, &scored.id);
    drop(media);
    drop(collector);
    drop(store);

    // The compact snapshot has the original prompt, but omits every previously collected step.
    fs::write(&transcript, format!("{prompt}\n")).unwrap();
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    selection.history = true;
    collector.select(DEFAULT_PROJECT, &[selection]).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let (after, count) = store
        .traces(DEFAULT_PROJECT, &TraceFilter::default(), 20, 0)
        .unwrap();
    assert_eq!(count, 2 + usize::from(retain_with_trace_score));
    let reunited = after
        .iter()
        .find(|trace| trace.input == "old prompt")
        .unwrap();
    assert_eq!(reunited.output, "live reply");
    assert_eq!(Some(reunited.start_ns), parse_time(&json!(TIME)));
    let (observations, count) = store
        .observations(DEFAULT_PROJECT, None, None, 20, 0)
        .unwrap();
    assert_eq!(count, 5);
    for earlier in live_observations {
        let moved = observations
            .iter()
            .find(|row| row.id == earlier.id)
            .unwrap();
        assert_eq!(moved.trace_id, reunited.id);
        assert_eq!(moved.output, earlier.output);
        assert_eq!(moved.end_ns, earlier.end_ns);
        if moved.kind == "GENERATION" {
            assert_eq!(moved.input, "old prompt");
            assert_eq!(moved.start_ns, reunited.start_ns);
        } else {
            assert_eq!(moved.start_ns, earlier.start_ns);
        }
    }
    let retained = store.trace(DEFAULT_PROJECT, &orphan.id).unwrap();
    if retain_with_trace_score {
        assert!(retained.unwrap().output.is_null());
        let (scores, count) = store
            .scores(DEFAULT_PROJECT, Some(&orphan.id), None, 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(scores[0]["id"], "trace-score");
    } else {
        assert!(retained.is_none());
    }
    let (scores, count) = store
        .scores(DEFAULT_PROJECT, Some(&reunited.id), None, 10, 0)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(scores[0]["id"], "reply-score");
    assert_eq!(scores[0]["traceId"], reunited.id);
    let saved_item = store
        .resource(DEFAULT_PROJECT, "dataset-items", item_id)
        .unwrap()
        .unwrap();
    assert_eq!(saved_item["sourceTraceId"], reunited.id);
    assert_eq!(
        saved_item["sourceObservationId"],
        item["sourceObservationId"]
    );
    assert_eq!(saved_item["input"], "Saved input");
    let media = Connection::open(&db).unwrap();
    let (owner, linked_trace, observation, bytes): (String, String, String, Vec<u8>) = media.query_row(
        "SELECT m.trace,l.trace,l.observation,m.bytes FROM media m JOIN media_trace_links l ON l.project=m.project AND l.media_id=m.id
         WHERE m.project=?1 AND m.id='fixture-media'", [DEFAULT_PROJECT], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).unwrap();
    assert_eq!(owner, reunited.id);
    assert_eq!(linked_trace, reunited.id);
    assert_eq!(observation, item["sourceObservationId"]);
    assert_eq!(bytes, [0xab]);
    assert!(
        after
            .iter()
            .any(|trace| trace.input == "next prompt" && trace.output == "next reply")
    );
    if retain_with_trace_score {
        media.execute("UPDATE traces SET data=json_set(data,'$.output','live reply') WHERE project=?1 AND id=?2",
            params![DEFAULT_PROJECT, orphan.id]).unwrap();
        media
            .execute(
                "UPDATE agent_cursors SET data=json_set(data,'$.transcript_version',3)",
                [],
            )
            .unwrap();
        collector.update(DEFAULT_PROJECT).unwrap();
        assert!(
            store
                .trace(DEFAULT_PROJECT, &orphan.id)
                .unwrap()
                .unwrap()
                .output
                .is_null()
        );
    }
}

#[test]
fn antigravity_upgrades_stale_links_and_keeps_shared_media_readable() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity");
    lines(
        &antigravity_log(&root.join("brain"), "transcript.jsonl"),
        &[
            antigravity_step(0, "USER_INPUT", TIME, "prompt"),
            antigravity_step(1, "PLANNER_RESPONSE", TIME, "reply"),
        ],
    );
    let project = DEFAULT_PROJECT;
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    collector
        .select(
            project,
            &[Selection {
                agent: Agent::Antigravity,
                root,
                history: true,
            }],
        )
        .unwrap();
    collector.update(project).unwrap();
    let observations = store
        .observations(project, None, Some("GENERATION"), 1, 0)
        .unwrap()
        .0;
    let observation = &observations[0];
    let trace = store
        .trace(project, &observation.trace_id)
        .unwrap()
        .unwrap();
    let previous = "legacy-orphan";
    store
        .ingest(
            project,
            &[Record {
                trace: Trace {
                    id: previous.to_owned(),
                    ..trace.clone()
                },
                observation: None,
                root: true,
            }],
        )
        .unwrap();

    let dataset = store
        .put_resource(project, "datasets", json!({"name":"Versioned fixtures"}))
        .unwrap();
    let item = store
        .put_resource(
            project,
            "dataset-items",
            json!({"datasetId":dataset["id"], "input":"Original input",
        "sourceTraceId":previous, "sourceObservationId":observation.id}),
        )
        .unwrap();
    let item_id = item["id"].as_str().unwrap();
    let legacy = Connection::open(&db).unwrap();
    antigravity_fixture_media(&legacy, previous, &observation.id);
    // The attachment is shared with the previous trace and already linked to the destination.
    legacy.execute("INSERT INTO media_trace_links VALUES(?1,'fixture-media',?2,'','input'),(?1,'fixture-media',?3,?4,'output')",
        params![project, previous, trace.id, observation.id]).unwrap();
    let old_version: i64 = legacy
        .query_row(
            "SELECT min(version_ms) FROM dataset_item_history WHERE project=?1 AND item=?2",
            params![project, item_id],
            |row| row.get(0),
        )
        .unwrap();
    let history_only_trace = "retained-by-history-only";
    store
        .ingest(
            project,
            &[Record {
                trace: Trace {
                    id: history_only_trace.to_owned(),
                    ..trace.clone()
                },
                observation: None,
                root: true,
            }],
        )
        .unwrap();
    for (archived_item, original_trace) in [
        ("edited-item", history_only_trace),
        ("deleted-item", "pruned-before-upgrade"),
    ] {
        legacy.execute("INSERT INTO dataset_item_history(project,dataset,item,version_ms,deleted,data) VALUES(?1,?2,?3,1,0,?4)",
            params![project, dataset["id"].as_str().unwrap(), archived_item, json!({
                "id":archived_item, "datasetId":dataset["id"], "sourceTraceId":original_trace,
                "sourceObservationId":observation.id, "input":"Original historical input",
            }).to_string()]).unwrap();
    }
    let scored_trace = "retained-by-observation-score";
    store
        .ingest(
            project,
            &[Record {
                trace: Trace {
                    id: scored_trace.to_owned(),
                    ..trace.clone()
                },
                observation: None,
                root: true,
            }],
        )
        .unwrap();
    let score = store.put_score(project, json!({
        "traceId":scored_trace, "observationId":observation.id, "name":"quality", "value":0.7,
    })).unwrap();
    legacy
        .execute(
            "UPDATE agent_cursors SET data=json_set(data,'$.transcript_version',6)",
            [],
        )
        .unwrap();
    collector.update(project).unwrap();
    collector.update(project).unwrap();

    let saved = store
        .resource(project, "dataset-items", item_id)
        .unwrap()
        .unwrap();
    assert_eq!(saved["sourceTraceId"], trace.id);
    let (source, input): (String, String) = legacy.query_row(
        "SELECT data->>'$.sourceTraceId',data->>'$.input' FROM dataset_item_history WHERE project=?1 AND item=?2 AND version_ms=?3",
        params![project, item_id, old_version], |row| Ok((row.get(0)?,row.get(1)?))).unwrap();
    assert_eq!(source, trace.id);
    assert_eq!(input, "Original input");
    let mut historic = legacy
        .prepare(
            "SELECT data->>'$.sourceTraceId',data->>'$.input' FROM dataset_item_history
        WHERE project=?1 AND item IN ('edited-item','deleted-item') AND version_ms=1 ORDER BY item",
        )
        .unwrap();
    let sources = historic
        .query_map([project], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        sources,
        vec![(trace.id.clone(), "Original historical input".to_owned()); 2]
    );
    assert!(store.trace(project, history_only_trace).unwrap().is_none());
    let (scores, count) = store
        .scores(project, Some(&trace.id), Some("quality"), 10, 0)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(scores[0]["id"], score["id"]);
    assert_eq!(scores[0]["traceId"], trace.id);
    assert_eq!(scores[0]["observationId"], observation.id);
    assert_eq!(scores[0]["value"], 0.7);
    assert!(store.trace(project, scored_trace).unwrap().is_none());
    let links: i64 = legacy
        .query_row(
            "SELECT count(*) FROM media_trace_links WHERE project=?1 AND observation=?2",
            params![project, observation.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(links, 1);
    assert!(store.trace(project, previous).unwrap().is_some());
    assert!(store.delete_trace(project, previous).unwrap());
    let (owner, linked_trace, bytes): (String, String, Vec<u8>) = legacy.query_row(
        "SELECT m.trace,l.trace,m.bytes FROM media m JOIN media_trace_links l ON l.project=m.project AND l.media_id=m.id
         WHERE m.project=?1 AND l.observation=?2", params![project, observation.id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
    assert_eq!(owner, trace.id);
    assert_eq!(linked_trace, trace.id);
    assert_eq!(bytes, [0xab]);
}

#[test]
fn antigravity_reports_directory_permission_failure_and_recovers_on_retry() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("test.sqlite");
    let root = temp.path().join("antigravity");
    let brain = root.join("brain");
    let transcript = antigravity_log(&brain, "transcript.jsonl");
    lines(
        &transcript,
        &[antigravity_step(0, "USER_INPUT", TIME, "prompt")],
    );
    // A conversation without logs is valid and must remain distinct from denied access.
    fs::create_dir(brain.join("conversation-without-logs")).unwrap();
    let generated = transcript.parent().unwrap().parent().unwrap();
    let permissions = fs::metadata(generated).unwrap().permissions();
    fs::set_permissions(generated, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = transcript
        .symlink_metadata()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied);
    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    let selection = Selection {
        agent: Agent::Antigravity,
        root,
        history: true,
    };
    collector
        .select(DEFAULT_PROJECT, std::slice::from_ref(&selection))
        .unwrap();
    let result = collector.update(DEFAULT_PROJECT);
    fs::set_permissions(generated, permissions).unwrap();
    // Privileged test runners can traverse directories with mode 000.
    if !denied {
        return;
    }
    result.unwrap();
    let notices = store.notifications(DEFAULT_PROJECT).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["level"], "error");
    assert_eq!(
        notices[0]["message"],
        "Session directory permission denied. Check access and retry."
    );
    drop(collector);
    drop(store);

    let store = Store::open(&db).unwrap();
    let collector = Collector::new(store.clone());
    let sources = json!(collector.sources(DEFAULT_PROJECT).unwrap());
    assert_eq!(sources[0]["active"], true);
    assert_eq!(sources[0]["pending"], false);
    assert_eq!(sources[0]["importError"], "permission-denied");
    collector.select(DEFAULT_PROJECT, &[selection]).unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    let sources = json!(collector.sources(DEFAULT_PROJECT).unwrap());
    assert!(sources[0]["importError"].is_null());
    assert_eq!(
        store
            .observations(DEFAULT_PROJECT, None, None, 20, 0)
            .unwrap()
            .1,
        1
    );
    assert!(
        store
            .notifications(DEFAULT_PROJECT)
            .unwrap()
            .iter()
            .any(|notice| notice["level"] == "success"
                && notice["message"] == "Connected · 1 files · 1 records imported")
    );
}
