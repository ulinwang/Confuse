use confuse::{
    agents::{Agent, Collector, Discovery, Selection},
    model::{Record, Trace, TraceFilter, iso, now_ns, parse_time, usage_total},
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

const TIME: &str = "2026-09-01T12:00:00Z";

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
