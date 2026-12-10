mod kimi;

use super::Agent;
use crate::{
    model::{Observation, Record, Trace, parse_time, stable_id},
    store::Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn is_kimi_wire(line: &Value) -> bool {
    line["type"].as_str().is_some_and(|kind| kind.contains('.'))
}

fn kimi_legacy_message(line: &Value) -> Option<(&str, &Value)> {
    let wire = line
        .get("message")
        .filter(|message| message.get("type").is_some())
        .unwrap_or(line);
    Some((wire["type"].as_str()?, wire.get("payload").unwrap_or(wire)))
}

fn kimi_legacy_call_id(payload: &Value) -> Option<String> {
    string(payload, "tool_call_id").or_else(|| string(payload, "id"))
}

fn event_time(line: &Value, received: i64) -> i64 {
    line.get("timestamp")
        .or_else(|| line.get("time"))
        .or_else(|| line["message"].get("timestamp"))
        .and_then(parse_time)
        .unwrap_or(received)
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Session {
    pub id: String,
    turn: String,
    model: Option<String>,
    inputs: BTreeMap<String, (Value, i64)>,
    entry_turns: BTreeMap<String, String>,
    #[serde(skip)]
    antigravity_prompts: BTreeMap<u64, String>,
    kimi_step: u64,
    kimi_output: String,
    kimi_usage: Value,
    #[serde(default = "kimi::Wire::unverified")]
    kimi_wire: kimi::Wire,
    codex_usage_total: Value,
    #[serde(default)]
    codex_tool_ids: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codex_legacy_tool_ids: Option<BTreeMap<String, String>>,
}

#[derive(Default)]
struct Event {
    role: &'static str,
    id: Option<String>,
    observation_alias: Option<String>,
    parent: Option<String>,
    turn: Option<String>,
    label: Option<String>,
    model: Option<String>,
    start_ns: Option<i64>,
    input: Option<Value>,
    content: Value,
    usage: Value,
    cost: Value,
    metadata: Value,
    error: Option<String>,
    kimi_tool: Option<KimiToolKind>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KimiToolKind {
    Call,
    Result,
    Mirror,
}

pub(super) struct KimiTool {
    pub(super) kind: KimiToolKind,
    pub(super) legacy_id: String,
}

pub(super) struct NormalizedRecord {
    pub record: Record,
    pub identified_kimi_generation: bool,
    pub observation_alias: Option<String>,
    pub kimi_tool: Option<KimiTool>,
}

impl Session {
    pub fn begin_antigravity_snapshot(&mut self) {
        // A compact transcript can omit a prompt already imported in an earlier snapshot.
        self.antigravity_prompts = self
            .inputs
            .keys()
            .filter_map(|id| Some((id.parse().ok()?, id.clone())))
            .collect();
    }

    pub(super) fn restore_codex_tool_ids(
        &mut self,
        store: &Store,
        project: &str,
        fallback_id: &str,
    ) -> anyhow::Result<()> {
        if self.codex_legacy_tool_ids.is_none() {
            let session = if self.id.is_empty() {
                fallback_id
            } else {
                &self.id
            };
            self.codex_legacy_tool_ids = Some(super::codex::restore_tool_ids(
                store,
                project,
                session,
                &self.entry_turns,
            )?);
        }
        Ok(())
    }

    fn learn_header(&mut self, line: &Value) {
        match line.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                if let Some(id) = string(&line["payload"], "id") {
                    self.id = id;
                }
            }
            Some("session" | "session_header") => {
                if let Some(id) = string(line, "id").or_else(|| string(line, "sessionId")) {
                    self.id = id;
                }
            }
            _ => {}
        }
        if let Some(id) = string(line, "sessionId") {
            self.id = id;
        }
    }

    pub(super) fn learn_baseline(&mut self, agent: Agent, line: &Value, index: u64, cutoff: i64) {
        self.learn_header(line);
        if agent != Agent::KimiCode {
            return;
        }
        if is_kimi_wire(line) {
            self.kimi_wire(
                line,
                index,
                event_time(line, cutoff),
                kimi::Capture::Baseline,
            );
        } else if let Some((kind, payload)) = kimi_legacy_message(line) {
            match kind {
                "TurnBegin" | "turn_begin" | "user" => {
                    self.turn = string(payload, "id").unwrap_or_else(|| index.to_string());
                    self.kimi_step = 0;
                    self.kimi_output.clear();
                    self.kimi_usage = Value::Null;
                }
                "ToolCall" if !self.turn.is_empty() => {
                    if let Some(id) = kimi_legacy_call_id(payload) {
                        self.entry_turns
                            .insert(format!("ToolCall:{id}"), self.turn.clone());
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn restore_kimi_legacy_call_turn(
        &mut self,
        store: &Store,
        project: &str,
        line: &Value,
        fallback_id: &str,
    ) -> anyhow::Result<()> {
        if is_kimi_wire(line) {
            return Ok(());
        }
        let Some(("ToolResult", payload)) = kimi_legacy_message(line) else {
            return Ok(());
        };
        let Some(id) = kimi_legacy_call_id(payload) else {
            return Ok(());
        };
        let parent = format!("ToolCall:{id}");
        if self.entry_turns.contains_key(&parent) {
            return Ok(());
        }
        // Some saved cursors contain the turn prompts but lack legacy call
        // entries. Use a stored call within those same known turns as proof.
        let session = string(line, "sessionId");
        let scope = session
            .as_deref()
            .or_else(|| (!self.id.is_empty()).then_some(self.id.as_str()))
            .unwrap_or(fallback_id);
        if let Some(turn) = super::kimi::stored_legacy_call_turn(
            store,
            project,
            scope,
            &parent,
            &self.turn,
            self.inputs.keys(),
        )? {
            self.entry_turns.insert(parent, turn);
        }
        Ok(())
    }

    pub(super) fn has_records(&self) -> bool {
        !self.turn.is_empty()
    }

    pub(super) fn normalize(
        &mut self,
        agent: Agent,
        line: &Value,
        index: u64,
        fallback_id: &str,
        received: i64,
        history: bool,
    ) -> Option<NormalizedRecord> {
        let antigravity = agent.is_antigravity();
        let time = if antigravity {
            line.get("created_at")
                .and_then(parse_time)
                .unwrap_or(received)
        } else {
            self.learn_header(line);
            event_time(line, received)
        };
        let kimi_wire = agent == Agent::KimiCode && is_kimi_wire(line);
        let event = match agent {
            Agent::Pi | Agent::ClaudeCode => self.message(agent, line)?,
            Agent::Codex => self.codex(line)?,
            Agent::KimiCode if kimi_wire => {
                let capture = if history {
                    kimi::Capture::History
                } else {
                    kimi::Capture::Live
                };
                self.kimi_wire(line, index, time, capture)?
            }
            Agent::KimiCode => self.kimi_legacy(line)?,
            Agent::DeepSeekHarness => self.dsh(line)?,
            Agent::Antigravity | Agent::AntigravityIde => self.antigravity(line)?,
        };
        let identified_kimi_generation =
            kimi_wire && event.role == "assistant" && event.id.is_some();
        let id = event.id.unwrap_or_else(|| index.to_string());
        let kind = match event.role {
            "user" | "turn_end" | "error" => "EVENT",
            "assistant" => "GENERATION",
            "tool" => "TOOL",
            "usage" => "GENERATION",
            _ => return None,
        };
        let uses_entry_turns = !kimi_wire || event.kimi_tool.is_none();
        let turn = event
            .turn
            .or_else(|| {
                if event.role == "user" || !uses_entry_turns {
                    None
                } else {
                    event
                        .parent
                        .as_ref()
                        .and_then(|parent| self.entry_turns.get(parent))
                        .cloned()
                }
            })
            .unwrap_or_else(|| {
                if event.role == "user" || self.turn.is_empty() {
                    id.clone()
                } else {
                    self.turn.clone()
                }
            });
        let late_result = if matches!(
            event.kimi_tool,
            Some(KimiToolKind::Result | KimiToolKind::Mirror)
        ) {
            let current = if kimi_wire {
                self.kimi_wire.latest_turn()
            } else {
                Some(self.turn.as_str())
            };
            current.is_some_and(|current| current != turn)
        } else {
            agent == Agent::Codex && event.metadata["toolResult"] == true
        };
        if !late_result || self.turn.is_empty() {
            self.turn = turn.clone();
        }
        if event.role != "turn_end" && uses_entry_turns {
            self.entry_turns.insert(id.clone(), turn.clone());
        }
        if event.role == "user" {
            self.inputs
                .insert(turn.clone(), (event.content.clone(), time));
            if antigravity && let Ok(step) = id.parse() {
                self.antigravity_prompts.insert(step, id.clone());
            }
        }
        let (input, start) = self
            .inputs
            .get(&turn)
            .cloned()
            .unwrap_or((Value::Null, event.start_ns.unwrap_or(time)));
        let session = if antigravity {
            fallback_id
        } else if self.id.is_empty() && kimi_wire {
            super::kimi::session_id(fallback_id)
        } else if self.id.is_empty() {
            fallback_id
        } else {
            &self.id
        };
        let scope = if kimi_wire { fallback_id } else { session };
        let session_id = format!("{}:{session}", agent.id());
        let trace_id = stable_id(&[agent.id(), scope, &turn], 16);
        let legacy_id = stable_id(&[agent.id(), scope, &id], 8);
        let observation_id = if event.kimi_tool.is_some() {
            super::kimi::tool_id(&trace_id, &legacy_id)
        } else {
            legacy_id.clone()
        };
        let observation_alias = event
            .observation_alias
            .map(|alias| stable_id(&[agent.id(), scope, &alias], 8));
        let parent = event
            .parent
            .map(|value| {
                let id = stable_id(&[agent.id(), scope, &value], 8);
                if matches!(
                    event.kimi_tool,
                    Some(KimiToolKind::Result | KimiToolKind::Mirror)
                ) {
                    super::kimi::tool_id(&trace_id, &id)
                } else {
                    id
                }
            })
            .or_else(|| (agent == Agent::Codex).then(|| super::codex::turn_span_id(&trace_id)));
        let label = event.label.unwrap_or_else(|| match event.role {
            "user" => "User message".to_owned(),
            "tool" => "Tool".to_owned(),
            "usage" => "Token usage".to_owned(),
            _ => "Model response".to_owned(),
        });
        let output = if matches!(event.role, "user" | "usage" | "turn_end") {
            Value::Null
        } else {
            event.content
        };
        let trace = Trace {
            id: trace_id.clone(),
            name: agent.label().to_owned(),
            source: agent.label().to_owned(),
            session_id: Some(session_id),
            environment: "default".to_owned(),
            input: input.clone(),
            output: if event.role == "assistant" && !antigravity {
                output.clone()
            } else {
                Value::Null
            },
            metadata: json!({"agent":agent.id()}),
            tags: vec![agent.id().to_owned()],
            start_ns: start,
            end_ns: time.max(start),
            received_ns: received,
            ..Default::default()
        };
        let observation = (event.role != "turn_end").then(|| Observation {
            id: observation_id,
            trace_id,
            parent_id: parent,
            kind: kind.to_owned(),
            name: label,
            model: event.model.or_else(|| self.model.clone()),
            level: if event.error.is_some() {
                "ERROR"
            } else {
                "DEFAULT"
            }
            .to_owned(),
            status_message: event.error,
            environment: "default".to_owned(),
            input: event
                .input
                .unwrap_or(if matches!(event.role, "assistant" | "user") {
                    input
                } else {
                    Value::Null
                }),
            output,
            metadata: event.metadata,
            usage: event.usage,
            cost: event.cost,
            start_ns: event.start_ns.unwrap_or(if event.role == "assistant" {
                start
            } else {
                time
            }),
            end_ns: time.max(start),
            ..Default::default()
        });
        Some(NormalizedRecord {
            record: Record {
                trace,
                observation,
                root: matches!(event.role, "user" | "assistant"),
            },
            identified_kimi_generation,
            observation_alias,
            kimi_tool: event.kimi_tool.map(|kind| KimiTool { kind, legacy_id }),
        })
    }

    fn antigravity(&self, line: &Value) -> Option<Event> {
        let status = line["status"].as_str()?;
        if !matches!(status, "DONE" | "ERROR") {
            return None;
        }
        let kind = line["type"].as_str()?;
        let (role, label) = match kind {
            "USER_INPUT" if !line["content"].is_null() => ("user", None),
            "PLANNER_RESPONSE" => ("assistant", None),
            "ERROR_MESSAGE" => ("error", Some("Agent error".to_owned())),
            "SYSTEM_MESSAGE" | "USER_INPUT" | "CONVERSATION_HISTORY" | "CHECKPOINT" => return None,
            "GENERIC" if line["source"] == "MODEL" => ("tool", Some("Tool result".to_owned())),
            _ if line["source"] == "MODEL" => ("tool", Some(kind.to_owned())),
            _ => return None,
        };
        let id = antigravity_step_id(&line["step_index"])?;
        let step_index = id.parse::<u64>().ok();
        let turn = if role == "user" {
            Some(id.clone())
        } else {
            step_index
                .and_then(|step| self.antigravity_prompts.range(..step).next_back())
                .map(|(_, prompt)| prompt)
                .or_else(|| self.entry_turns.get(&id))
                // A newly visible early step must not inherit the previous scan's last turn.
                .or_else(|| (step_index? < self.turn.parse::<u64>().ok()?).then_some(&id))
                .cloned()
        };
        let mut metadata = json!({"stepIndex": line["step_index"], "type": kind});
        for (field, key) in [
            ("tool_calls", "toolCalls"),
            ("truncated_fields", "truncatedFields"),
        ] {
            if let Some(value) = line.get(field).and_then(Value::as_array) {
                metadata[key] = json!(value);
            }
        }
        Some(Event {
            role,
            turn,
            id: Some(id),
            label,
            model: string(line, "model"),
            content: visible_content(&line["content"]),
            usage: usage(line),
            metadata,
            error: string(line, "error").or_else(|| {
                (status == "ERROR" || kind == "ERROR_MESSAGE")
                    .then(|| "Antigravity step failed".to_owned())
            }),
            ..Default::default()
        })
    }

    fn message(&mut self, agent: Agent, line: &Value) -> Option<Event> {
        let message = &line["message"];
        let record_type = line["type"].as_str().unwrap_or_default();
        if record_type == "model_change" {
            self.model = string(line, "modelId");
            return None;
        }
        let role = message_role(
            message["role"].as_str().unwrap_or(record_type),
            &message["content"],
        )?;
        let token_usage = &message["usage"];
        let identifier = if agent == Agent::ClaudeCode && role == "assistant" {
            string(message, "id").or_else(|| string(line, "uuid"))
        } else {
            string(line, "id").or_else(|| string(line, "uuid"))
        };
        let parent = string(line, "parentId").or_else(|| string(line, "parentUuid"));
        let tool_call = string(message, "toolCallId").or_else(|| {
            message["content"]
                .as_array()?
                .iter()
                .find_map(|part| string(part, "tool_use_id"))
        });
        if agent == Agent::ClaudeCode
            && let (Some(uuid), Some(preferred)) = (string(line, "uuid"), identifier.as_ref())
            && uuid != *preferred
        {
            let turn = parent
                .as_ref()
                .and_then(|p| self.entry_turns.get(p))
                .unwrap_or(&self.turn)
                .clone();
            self.entry_turns.insert(uuid, turn);
        }
        Some(Event {
            role,
            id: identifier,
            parent,
            label: string(message, "toolName"),
            model: string(message, "model"),
            content: visible_content(&message["content"]),
            usage: usage(token_usage),
            cost: token_usage.get("cost").cloned().unwrap_or_default(),
            metadata: json!({"toolCallId":tool_call,"entryId":line.get("id").or_else(||line.get("uuid")),"provider":message.get("provider")}),
            error: message
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                .then(|| "Tool failed".to_owned()),
            ..Default::default()
        })
    }

    fn codex(&mut self, line: &Value) -> Option<Event> {
        let payload = &line["payload"];
        let kind = payload["type"].as_str().unwrap_or_default();
        match line["type"].as_str()? {
            "turn_context" => {
                self.model = string(payload, "model").or_else(|| self.model.clone());
                if let Some(turn) = string(payload, "turn_id") {
                    self.turn = turn;
                }
                None
            }
            "event_msg" => match kind {
                "task_started" | "turn_started" => {
                    if let Some(turn) = string(payload, "turn_id") {
                        self.turn = turn;
                    }
                    None
                }
                "token_count" => {
                    let info = &payload["info"];
                    if info.is_null() {
                        return None;
                    }
                    let total = usage(&info["total_token_usage"]);
                    let increment = if total.as_object().is_some_and(|u| !u.is_empty()) {
                        let previous =
                            std::mem::replace(&mut self.codex_usage_total, total.clone());
                        let mut increment = Map::new();
                        if let Some(entries) = total.as_object() {
                            for (name, value) in entries {
                                if let Some(value) = value.as_i64() {
                                    let old = previous[name].as_i64().unwrap_or(0);
                                    increment.insert(
                                        name.clone(),
                                        json!(if value >= old { value - old } else { value }),
                                    );
                                }
                            }
                        }
                        Value::Object(increment)
                    } else {
                        usage(&info["last_token_usage"])
                    };
                    Some(Event {
                        role: "usage",
                        usage: increment,
                        ..Default::default()
                    })
                }
                _ => None,
            },
            "response_item" => {
                let role = match kind {
                    "message" => match payload["role"].as_str()? {
                        "user" => "user",
                        "assistant" => "assistant",
                        _ => return None,
                    },
                    "function_call"
                    | "custom_tool_call"
                    | "function_call_output"
                    | "custom_tool_call_output"
                    | "web_search_call" => "tool",
                    _ => return None,
                };
                let content = visible_content(
                    payload
                        .get("content")
                        .or_else(|| payload.get("output"))
                        .or_else(|| payload.get("arguments"))
                        .or_else(|| payload.get("input"))
                        .unwrap_or(&Value::Null),
                );
                let call_id = payload["call_id"].as_str().filter(|id| !id.is_empty());
                let raw_id = string(payload, "id");
                let id = raw_id
                    .clone()
                    .or_else(|| call_id.map(|call| format!("{kind}:{call}")));
                let result_kind = kind.strip_suffix("_output");
                let parent = result_kind.zip(call_id).map(|(kind, call)| {
                    let key = format!("{kind}:{call}");
                    self.codex_tool_ids
                        .get(&key)
                        .or_else(|| self.entry_turns.contains_key(&key).then_some(&key))
                        .or_else(|| self.codex_legacy_tool_ids.as_ref()?.get(call))
                        .cloned()
                        .unwrap_or(key)
                });
                if role == "tool"
                    && result_kind.is_none()
                    && let (Some(call), Some(raw_id)) = (call_id, raw_id)
                {
                    self.codex_tool_ids.insert(format!("{kind}:{call}"), raw_id);
                }
                let turn = parent
                    .as_ref()
                    .and_then(|id| self.entry_turns.get(id).cloned())
                    .or_else(|| (!self.turn.is_empty()).then(|| self.turn.clone()));
                let mut metadata = json!({"toolCallId":payload.get("call_id")});
                if result_kind.is_some() {
                    metadata["toolResult"] = json!(true);
                }
                Some(Event {
                    role,
                    id,
                    parent,
                    turn,
                    label: string(payload, "name"),
                    content,
                    metadata,
                    ..Default::default()
                })
            }
            _ => None,
        }
    }

    fn kimi_legacy(&mut self, line: &Value) -> Option<Event> {
        let (kind, payload) = kimi_legacy_message(line)?;
        match kind {
            "TurnBegin" | "turn_begin" | "user" => {
                self.kimi_step = 0;
                self.kimi_output.clear();
                self.kimi_usage = Value::Null;
                Some(Event {
                    role: "user",
                    id: string(payload, "id"),
                    content: visible_content(
                        payload
                            .get("user_input")
                            .or_else(|| payload.get("content"))
                            .unwrap_or(&Value::Null),
                    ),
                    ..Default::default()
                })
            }
            "StepBegin" => {
                self.kimi_step += 1;
                self.kimi_output.clear();
                self.kimi_usage = Value::Null;
                None
            }
            "StatusUpdate" => {
                if let Some(tokens) = payload.get("token_usage").or_else(|| payload.get("usage")) {
                    self.kimi_usage = usage(tokens);
                }
                if let Some(model) = string(payload, "model") {
                    self.model = Some(model);
                }
                self.kimi_generation()
            }
            "ContentPart" | "TextPart" => {
                if payload["type"]
                    .as_str()
                    .is_some_and(|s| !matches!(s, "text" | "text-delta"))
                {
                    return None;
                }
                if let Some(delta) = payload
                    .get("text")
                    .or_else(|| payload.get("content"))
                    .and_then(Value::as_str)
                    && self.kimi_output.len() + delta.len() < 512_000
                {
                    self.kimi_output.push_str(delta);
                }
                self.kimi_generation()
            }
            "StepEnd" | "TurnEnd" => self.kimi_generation(),
            "ToolCall" | "ToolResult" => {
                let id = kimi_legacy_call_id(payload);
                Some(Event {
                    role: "tool",
                    kimi_tool: Some(if kind == "ToolResult" {
                        KimiToolKind::Result
                    } else {
                        KimiToolKind::Call
                    }),
                    id: id.as_ref().map(|id| format!("{kind}:{id}")),
                    parent: if kind == "ToolResult" {
                        id.map(|id| format!("ToolCall:{id}"))
                    } else {
                        None
                    },
                    label: string(payload, "name").or_else(|| string(&payload["function"], "name")),
                    content: visible_content(
                        payload
                            .get("result")
                            .or_else(|| payload.get("return_value"))
                            .or_else(|| payload.get("function"))
                            .unwrap_or(payload),
                    ),
                    ..Default::default()
                })
            }
            "assistant" => Some(Event {
                role: "assistant",
                content: visible_content(&payload["content"]),
                model: string(payload, "model"),
                usage: usage(&payload["usage"]),
                ..Default::default()
            }),
            _ => None,
        }
    }

    fn kimi_generation(&self) -> Option<Event> {
        if self.kimi_output.is_empty() && self.kimi_usage.is_null() {
            return None;
        }
        Some(Event {
            role: "assistant",
            id: Some(format!("{}:step:{}", self.turn, self.kimi_step)),
            content: json!(self.kimi_output),
            usage: self.kimi_usage.clone(),
            ..Default::default()
        })
    }

    fn dsh(&mut self, line: &Value) -> Option<Event> {
        let kind = line["type"].as_str()?;
        let data = line
            .get("data")
            .or_else(|| line.get("payload"))
            .unwrap_or(line);
        let message = data.get("message").unwrap_or(data);
        if kind == "turn/start" {
            if let Some(turn) = identifier(data, "turn") {
                self.turn = turn;
            }
            return None;
        }
        let role = match kind {
            "user/message" if !line.get("surfaceOp").is_some_and(Value::is_object) => "user",
            "assistant/message" => "assistant",
            "tool/start" | "tool/end" | "tool/result" | "tool/message" => "tool",
            _ => return None,
        };
        Some(Event {
            role,
            id: identifier(line, "seq").or_else(|| string(message, "id")),
            turn: identifier(data, "turn")
                .or_else(|| (!self.turn.is_empty()).then(|| self.turn.clone())),
            model: string(&message["source"], "model").or_else(|| string(message, "model")),
            label: string(data, "toolName").or_else(|| string(data, "name")),
            content: visible_content(
                message
                    .get("content")
                    .or_else(|| data.get("result"))
                    .unwrap_or(&Value::Null),
            ),
            usage: usage(data.get("usage").unwrap_or(&message["usage"])),
            metadata: json!({"toolCallId":data.get("toolCallId")}),
            ..Default::default()
        })
    }
}

fn string(data: &Value, key: &str) -> Option<String> {
    data.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(super) fn antigravity_step_id(index: &Value) -> Option<String> {
    index
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| index.as_u64().map(|id| id.to_string()))
}

fn identifier(data: &Value, key: &str) -> Option<String> {
    string(data, key).or_else(|| data.get(key)?.as_u64().map(|n| n.to_string()))
}

pub(crate) fn message_role(role: &str, content: &Value) -> Option<&'static str> {
    match role {
        "user" => {
            let is_tool_result = content
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["type"] == "tool_result"));
            Some(if is_tool_result { "tool" } else { "user" })
        }
        "assistant" => Some("assistant"),
        "toolResult" | "tool" | "tool_result" => Some("tool"),
        _ => None,
    }
}

fn visible_content(value: &Value) -> Value {
    match value {
        Value::Array(parts) => {
            let visible: Vec<_> = parts
                .iter()
                .filter(|part| {
                    !matches!(
                        part.get("type").and_then(Value::as_str),
                        Some(
                            "thinking"
                                | "redacted_thinking"
                                | "reasoning"
                                | "input_image"
                                | "image"
                        )
                    )
                })
                .cloned()
                .collect();
            if visible.is_empty() {
                Value::Null
            } else {
                Value::Array(visible)
            }
        }
        other => other.clone(),
    }
}

fn usage(value: &Value) -> Value {
    let mut result = Map::new();
    for (key, names) in [
        (
            "input",
            &[
                "input",
                "input_tokens",
                "inputTokens",
                "input_other",
                "prompt_tokens",
            ][..],
        ),
        (
            "output",
            &[
                "output",
                "output_tokens",
                "outputTokens",
                "completion_tokens",
            ][..],
        ),
        ("total", &["total", "total_tokens", "totalTokens"][..]),
        (
            "input_cached",
            &[
                "cacheRead",
                "cache_read_input_tokens",
                "cached_input_tokens",
                "cachedInputTokens",
                "input_cache_read",
                "cache_read_tokens",
            ][..],
        ),
        (
            "input_cache_write",
            &[
                "cacheWrite",
                "cache_creation_input_tokens",
                "cacheWriteTokens",
                "input_cache_creation",
            ][..],
        ),
        (
            "reasoning",
            &["reasoning_output_tokens", "reasoningOutputTokens"][..],
        ),
    ] {
        if let Some(amount) = names
            .iter()
            .find_map(|name| value.get(*name).and_then(Value::as_i64))
        {
            result.insert(key.to_owned(), json!(amount));
        }
    }
    Value::Object(result)
}
