use confuse::{
    model::{Record, Trace},
    store::Store,
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

#[path = "desktop/plugin_deleted_source.rs"]
mod plugin_deleted_source;
#[path = "desktop/plugin_model.rs"]
mod plugin_model;
#[path = "desktop/plugin_offline.rs"]
mod plugin_offline;
#[path = "desktop/procedures.rs"]
mod procedures;
#[path = "desktop/recap.rs"]
mod recap;

struct Desktop {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    id: u64,
}

impl Desktop {
    fn launch(data: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_confuse"))
            .args(["desktop", data.to_str().unwrap()])
            .env("CONFUSE_PORT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut app = Self {
            child,
            input,
            output,
            id: 0,
        };
        assert_eq!(app.receive()["ready"], true);
        app
    }
    fn receive(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn request(&mut self, action: &str, payload: Value) -> Value {
        let result = self.exchange(action, payload);
        assert!(result.get("error").is_none(), "{result}");
        result["result"].clone()
    }
    fn exchange(&mut self, action: &str, payload: Value) -> Value {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"id":self.id,"channel":action,"payload":payload})
        )
        .unwrap();
        self.input.flush().unwrap();
        let result = self.receive();
        assert_eq!(result["id"], self.id);
        result
    }
    fn wait_for(&mut self, action: &str, condition: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            let data = self.request(action, json!({}));
            if condition(&data) {
                return data;
            }
            assert!(
                Instant::now() < until,
                "timed out waiting for {action}: {data}"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }
    fn quit(&mut self) {
        assert_eq!(self.request("desktop.quit", json!({})), true);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                return;
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(30));
        }
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn append(path: &Path, entries: &[Value]) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for entry in entries {
        writeln!(file, "{entry}").unwrap();
    }
}

#[test]
fn desktop_backend_quits_and_recovers_agent_delta_from_disk() {
    let root = tempdir().unwrap();
    let data = root.path().join("state");
    let agents = root.path().join("sessions");
    fs::create_dir(&agents).unwrap();
    let log = agents.join("session.jsonl");
    append(
        &log,
        &[
            json!({"type":"session","version":3,"id":"fixture"}),
            json!({"type":"message","id":"old","message":{"role":"user","content":"existing message"}}),
        ],
    );
    let mut app = Desktop::launch(&data);
    let state = app.request("desktop.get-state", json!({}));
    assert_eq!(state["onboarded"], false);
    let url = state["sdkEndpoint"].as_str().unwrap();
    let address: SocketAddr = url.trim_start_matches("http://").parse().unwrap();
    assert!(TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok());
    app.request(
        "desktop.complete-onboarding",
        json!({"selections":[{"agent":"pi","root":agents,"history":false}]}),
    );
    app.wait_for("notifications.list", |value| {
        value.as_array().is_some_and(|rows| rows.len() == 1)
    });
    assert_eq!(app.request("traces.list", json!({}))["total"], 0);
    app.quit();
    assert!(TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err());

    append(
        &log,
        &[
            json!({"type":"message","id":"live","parentId":"old","message":{"role":"user","content":"appended while closed"}}),
            json!({"type":"message","id":"reply","parentId":"live","message":{"role":"assistant","content":"fixture response"}}),
        ],
    );
    let mut resumed = Desktop::launch(&data);
    assert_eq!(
        resumed.request("desktop.get-state", json!({}))["onboarded"],
        true
    );
    let result = resumed.wait_for("traces.list", |value| value["total"] == 1);
    assert_eq!(result["data"][0]["input"], "appended while closed");
    assert_eq!(result["data"][0]["output"], "fixture response");
    resumed.quit();
}

#[test]
fn desktop_agent_connection_reports_its_result_through_source_status() {
    let root = tempdir().unwrap();
    let data = root.path().join("state");
    let profile = root.path().join("profile");
    let logs = profile.join("brain/conversation/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let log = logs.join("transcript.jsonl");
    let mut running = json!({"step_index":1,"type":"PLANNER_RESPONSE","source":"MODEL",
        "status":"RUNNING","created_at":"2025-01-01T00:00:00Z","content":"fixture"});
    append(&log, &[running.clone()]);
    let mut app = Desktop::launch(&data);
    assert_eq!(
        app.request(
            "agents.connect",
            json!({"selections":[
                {"agent":"antigravity","root":profile,"history":false},
                {"agent":"antigravity-ide","root":root.path().join("missing"),"history":false}
            ]})
        ),
        json!({"state":"queued"})
    );
    assert_eq!(
        app.request("desktop.get-state", json!({}))["onboarded"],
        false
    );
    let is_ready = |sources: &Value| {
        sources.as_array().unwrap().iter().any(|source| {
            source["selection"]["agent"] == "antigravity"
                && source["active"] == true
                && source["preparation"].is_null()
        })
    };
    app.wait_for("agents.status", is_ready);
    running["status"] = json!("DONE");
    append(&log, &[running]);
    let traces = app.wait_for("traces.list", |value| value["total"] == 1);
    assert_eq!(traces["data"][0]["output"], "fixture");

    let failed = app.wait_for("agents.status", |sources| {
        sources.as_array().unwrap().iter().any(|source| {
            source["selection"]["agent"] == "antigravity-ide"
                && source["importError"] == "directory-unavailable"
        })
    });
    assert!(is_ready(&failed));
    app.quit();
}

#[test]
fn antigravity_reply_timestamp_corrections_recompute_trace_latency() {
    let root = tempdir().unwrap();
    let data = root.path().join("state");
    let profile = root.path().join("profile");
    let logs = profile.join("brain/conversation/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let log = logs.join("transcript.jsonl");
    let prompt = json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT",
        "status":"DONE","created_at":"2025-01-01T00:00:00Z","content":"prompt"});
    let mut reply = json!({"step_index":2,"type":"PLANNER_RESPONSE","source":"MODEL",
        "status":"DONE","created_at":"2025-01-01T00:00:20Z","content":"reply"});
    append(&log, &[prompt, reply.clone()]);
    let mut app = Desktop::launch(&data);
    app.request(
        "agents.connect",
        json!({"selections":[
            {"agent":"antigravity","root":profile,"history":true}
        ]}),
    );
    let traces = app.wait_for("traces.list", |value| value["total"] == 1);
    let trace_id = &traces["data"][0]["id"];
    assert_eq!(traces["data"][0]["latency"], 20.0);
    let detail = json!({"procedure":"traces.byIdWithObservationsAndScores",
        "input":{"projectId":"local","traceId":trace_id}});
    let metrics = json!({"procedure":"traces.metrics",
        "input":{"projectId":"local","traceIds":[trace_id]}});

    reply["created_at"] = json!("2025-01-01T00:00:05Z");
    fs::write(&log, format!("{reply}\n")).unwrap();
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        let result = app.request("langfuse.request", detail.clone());
        let rows = result["data"]["observations"].as_array().unwrap();
        let generation = rows.iter().find(|row| row["type"] == "GENERATION").unwrap();
        if generation["endTime"] == "2025-01-01T00:00:05.000Z" {
            assert_eq!(rows.len(), 2);
            assert_eq!(result["data"]["latency"], 5.0);
            assert_eq!(
                app.request("langfuse.request", metrics)["data"][0]["latency"],
                5.0
            );
            break;
        }
        assert!(Instant::now() < until, "{result}");
        thread::sleep(Duration::from_millis(100));
    }
    app.quit();
}

#[test]
fn upstream_calls_preserve_sdk_keys_and_scope_data_after_upgrade() {
    let root = tempdir().unwrap();
    let data = root.path().join("state");
    let sqlite = data.join("confuse.sqlite");
    let store = Store::open(&sqlite).unwrap();
    let saved = store.create_key("local", "sdk").unwrap();
    let other = store.create_project("Second").unwrap();
    for (project, trace_id) in [("local", "local-trace"), (other.id.as_str(), "other-trace")] {
        store
            .ingest(
                project,
                &[Record {
                    trace: Trace {
                        id: trace_id.to_owned(),
                        name: "upgrade fixture".to_owned(),
                        environment: "default".to_owned(),
                        start_ns: 1_798_883_200_000_000_000,
                        ..Trace::default()
                    },
                    root: true,
                    observation: None,
                }],
            )
            .unwrap();
    }
    drop(store);
    rusqlite::Connection::open(&sqlite)
        .unwrap()
        .execute("DROP TABLE key_attributes", [])
        .unwrap();

    let mut app = Desktop::launch(&data);
    let user = app.request("langfuse.session", json!({}));
    let projects = user["projects"].as_array().unwrap();
    assert_eq!(
        projects
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["local", &other.id]
    );
    let keys = app.request(
        "langfuse.request",
        json!({
            "procedure":"projectApiKeys.byProjectId","input":{"projectId":"local"}
        }),
    );
    assert_eq!(keys["data"][0]["publicKey"], saved.public_key);
    assert!(keys["data"][0].get("secretKey").is_none());
    let missing = app.request(
        "langfuse.request",
        json!({
            "procedure":"traces.byId","input":{"projectId":"local","traceId":"other-trace"}
        }),
    );
    assert_eq!(missing["error"]["code"], "NOT_FOUND");
    let filtered = app.request("langfuse.request", json!({
        "procedure":"traces.all","input":{"projectId":other.id,"page":1,"limit":1,
            "filter":[{"column":"name","type":"string","value":"upgrade fixture","operator":"="}]}
    }));
    assert_eq!(filtered["data"]["traces"][0]["id"], "other-trace");
    let second = app.request(
        "langfuse.request",
        json!({
            "procedure":"traces.all","input":{"projectId":other.id,"page":2,"limit":1}
        }),
    );
    assert_eq!(second["data"]["traces"], json!([]));
    assert!(
        filtered["dates"]
            .as_array()
            .unwrap()
            .contains(&json!("traces.0.timestamp"))
    );
    let unset = app.request(
        "langfuse.request",
        json!({
            "procedure":"traces.countAll","input":{}
        }),
    );
    assert_eq!(unset["error"]["code"], "BAD_REQUEST");
    app.quit();
    let store = Store::open(&sqlite).unwrap();
    assert_eq!(
        store
            .project_for_key(&saved.public_key, &saved.secret_key)
            .unwrap()
            .as_deref(),
        Some("local")
    );
}
