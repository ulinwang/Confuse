use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use confuse::{
    agents::{Agent, Collector, Discovery, Selection},
    api,
    model::{Observation, Record, Trace, TraceFilter, parse_time, stable_id, usage_total},
    store::{DEFAULT_PROJECT, Store},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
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
    drop(collector);
    drop(store);
    let conn = Connection::open(&db).unwrap();
    let internal_trace = stable_id(&["kimi-code", scope, "internal"], 16);
    let mirror_trace = stable_id(&["kimi-code", scope, "message:reply"], 16);
    let mirror_id = stable_id(&["kimi-code", scope, "message:reply"], 8);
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
            3
        );
        for trace in [&internal_trace, &mirror_trace] {
            assert!(store.trace(DEFAULT_PROJECT, trace).unwrap().is_some());
        }
        for id in ["internal", "message:reply"] {
            let score = store.score(DEFAULT_PROJECT, id).unwrap().unwrap();
            assert_eq!(score["traceId"], generation.trace_id);
            assert_eq!(score["observationId"], generation.id);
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

#[test]
fn kimi_history_keeps_tools_with_reused_ids_and_timestamps_in_each_turn() {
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
    let call_id = stable_id(&["kimi-code", scope, "tool-call:reused"], 8);
    let result_id = stable_id(&["kimi-code", scope, "tool-result:reused"], 8);
    let turn_id = |turn| stable_id(&["kimi-code", scope, turn], 16);
    for (turn, _) in cases {
        for id in [&call_id, &result_id] {
            store.put_score(DEFAULT_PROJECT, json!({
                "id":format!("{turn}-{id}"),"name":"tool score","value":1,"traceId":turn_id(turn),"observationId":id,
            })).unwrap();
        }
    }
    let check = |store: &Store| {
        for (turn, output) in cases {
            let trace_id = turn_id(turn);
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
    collector
        .select(DEFAULT_PROJECT, &[selection(true)])
        .unwrap();
    collector.update(DEFAULT_PROJECT).unwrap();
    check(&store);
    drop(collector);
    drop(store);

    // A v1 replay may already have lost the first turn's call and result.
    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "DELETE FROM observations WHERE project=?1 AND trace=?2 AND kind='TOOL'",
        (DEFAULT_PROJECT, turn_id("first")),
    )
    .unwrap();
    conn.execute(
        "UPDATE agent_cursors SET data=json_set(data,'$.kimi_history_version',1)",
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
    assert_eq!(version, 2);
}

#[test]
fn kimi_tool_mirrors_are_scoped_to_their_turn() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("kimi");
    let wire = root.join("sessions/wm_fixture/session_fixture/agents/main/wire.jsonl");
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
    let store = Store::memory().unwrap();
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
    for (version, commented, owner, observation_link) in [
        (0, false, None, None),
        (3, false, None, None),
        (0, true, None, None),
        (3, true, None, None),
        (3, false, Some("empty"), None),
        (3, false, None, Some("")),
        (0, false, Some("empty"), Some("result")),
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
            if commented {
                store.put_resource(DEFAULT_PROJECT, "comments", json!({
                    "objectType":"TRACE","objectId":empty.id,"content":"Keep the review discussion",
                })).unwrap();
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
        let keep = commented || has_media;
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
                "previous migration {version}, owner {owner:?}, link {observation_link:?}"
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
