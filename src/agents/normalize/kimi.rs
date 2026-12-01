use super::{Event, KimiToolKind, Session, string};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_OUTPUT: usize = 512_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Capture {
    Baseline,
    Live,
    History,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Wire {
    turn: Option<String>,
    #[serde(default)]
    last_turn: Option<String>,
    #[serde(default)]
    loop_turns: BTreeMap<String, String>,
    #[serde(default)]
    tool_calls: BTreeMap<String, WireCall>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    late_tool_results: BTreeMap<String, String>,
    #[serde(default)]
    prompt: Option<String>,
    step: Option<Step>,
    #[serde(default = "unknown_history")]
    skipped_history: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct WireCall {
    id: String,
    turn: String,
}

fn unknown_history() -> bool {
    true
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Step {
    id: String,
    turn: Option<String>,
    start_ns: i64,
    output: String,
    #[serde(default)]
    full_output: bool,
    usage: Value,
    ended: bool,
    message_id: Option<String>,
}

impl Session {
    pub(super) fn kimi_wire(
        &mut self,
        line: &Value,
        index: u64,
        time: i64,
        capture: Capture,
    ) -> Option<Event> {
        let emit = capture != Capture::Baseline;
        self.kimi_wire.skipped_history |= !emit;
        match line["type"].as_str()? {
            "agent.turn.started" => {
                let turn = string(line, "turnId");
                let wire = &mut self.kimi_wire;
                wire.retain_late_results(turn.as_deref());
                wire.turn.clone_from(&turn);
                if let Some(turn) = &turn {
                    wire.loop_turns.insert(turn.clone(), turn.clone());
                }
                wire.last_turn = Some(turn.unwrap_or_else(|| format!("started:{index}")));
                wire.prompt = None;
                wire.step = None;
                None
            }
            "turn.prompt" => {
                let prompt = string(line, "promptId").unwrap_or_else(|| index.to_string());
                let turn = string(line, "turnId")
                    .or_else(|| self.kimi_wire.turn.clone())
                    .unwrap_or_else(|| format!("prompt:{prompt}"));
                let prompt = format!("prompt:{prompt}");
                self.kimi_wire.retain_late_results(Some(&turn));
                self.kimi_wire.loop_turns.insert(turn.clone(), turn.clone());
                self.kimi_wire.turn = Some(turn.clone());
                self.kimi_wire.last_turn = Some(turn.clone());
                self.kimi_wire.prompt = emit.then(|| prompt.clone());
                self.kimi_wire.step = None;
                emit.then(|| Event {
                    role: "user",
                    id: Some(prompt),
                    turn: Some(turn),
                    content: text_content(&line["input"]),
                    ..Default::default()
                })
            }
            "turn.ended" | "agent.turn.ended" => {
                let prompt = self.kimi_wire.prompt.take();
                let turn = self.kimi_wire.turn.take()?;
                self.kimi_wire.last_turn = Some(turn.clone());
                (emit && (prompt.is_some() || self.turn == turn)).then_some(Event {
                    role: "turn_end",
                    turn: Some(turn),
                    ..Default::default()
                })
            }
            "context.append_loop_event" => self.kimi_loop(&line["event"], index, time, capture),
            _ if !emit => None,
            "llm.request" if line["kind"] == "loop" => {
                self.model = string(line, "model").or_else(|| self.model.clone());
                None
            }
            "usage.record" if line["usageScope"] == "turn" => {
                let step = self.kimi_wire.step.as_mut().filter(|step| !step.ended)?;
                self.model = string(line, "model").or_else(|| self.model.clone());
                step.usage = token_usage(&line["usage"]);
                step.generation(self.model.clone())
            }
            "agent.message.appended" => self.kimi_message(
                &line["message"]["message"],
                &line["message"]["meta"],
                line,
                index,
                false,
                capture,
            ),
            "context.append_message"
                if self.kimi_wire.turn.is_none() || line["message"]["role"] == "tool" =>
            {
                self.kimi_message(&line["message"], &Value::Null, line, index, true, capture)
            }
            _ => None,
        }
    }

    fn kimi_loop(
        &mut self,
        event: &Value,
        index: u64,
        time: i64,
        capture: Capture,
    ) -> Option<Event> {
        let emit = capture != Capture::Baseline;
        // Loop events can use an internal turn ID that differs from turn.prompt.
        let turn = self
            .kimi_wire
            .turn
            .clone()
            .or_else(|| string(event, "turnId"))
            .or_else(|| (!self.turn.is_empty()).then(|| self.turn.clone()));
        match event["type"].as_str()? {
            "step.begin" => {
                if let Some(turn) = &turn {
                    self.kimi_wire.remember_loop_turn(event, turn);
                }
                self.kimi_wire.turn = turn.clone();
                self.kimi_wire.step = Some(Step {
                    id: string(event, "uuid")?,
                    turn,
                    start_ns: time,
                    full_output: emit,
                    ..Default::default()
                });
                None
            }
            "step.end" => {
                let step = self.kimi_wire.step(string(event, "uuid")?, turn, time);
                step.ended = true;
                step.message_id = string(event, "messageId");
                if !emit {
                    step.full_output = false;
                    return None;
                }
                if let Some(tokens) = event.get("usage") {
                    step.usage = token_usage(tokens);
                }
                step.generation(self.model.clone())
            }
            "content.part" if event["part"]["type"] == "text" => {
                let step = self.kimi_wire.step(string(event, "stepUuid")?, turn, time);
                if !emit {
                    step.full_output = false;
                    return None;
                }
                let delta = event["part"]["text"].as_str()?;
                if step.output.len() + delta.len() <= MAX_OUTPUT {
                    step.output.push_str(delta);
                }
                step.generation(self.model.clone())
            }
            "tool.call" => {
                let id = string(event, "toolCallId")?;
                let uuid = string(event, "uuid");
                let turn = self.kimi_tool_turn(string(event, "turnId"), index);
                self.kimi_wire.remember_loop_turn(event, &turn);
                if let Some(uuid) = &uuid {
                    self.kimi_wire.tool_calls.insert(
                        uuid.clone(),
                        WireCall {
                            id: id.clone(),
                            turn: turn.clone(),
                        },
                    );
                }
                if !emit {
                    return None;
                }
                let parent = string(event, "stepUuid")
                    .map(|uuid| format!("step:{uuid}"))
                    .filter(|id| self.entry_turns.get(id) == Some(&turn))
                    .or_else(|| {
                        self.kimi_wire
                            .prompt
                            .clone()
                            .filter(|id| self.entry_turns.get(id) == Some(&turn))
                    });
                Some(Event {
                    role: "tool",
                    kimi_tool: Some(KimiToolKind::Call),
                    id: Some(format!("tool-call:{id}")),
                    turn: Some(turn),
                    parent,
                    label: string(event, "name"),
                    input: event.get("args").or_else(|| event.get("argsRaw")).cloned(),
                    metadata: json!({"toolCallId":id,"toolCallUuid":uuid}),
                    ..Default::default()
                })
            }
            "tool.result" => {
                let id = string(event, "toolCallId")?;
                let parent_uuid = string(event, "parentUuid");
                let (turn, identified) = self.kimi_result_turn(
                    &id,
                    parent_uuid.as_deref(),
                    string(event, "turnId"),
                    index,
                );
                if identified
                    && let Some(current) = self
                        .kimi_wire
                        .latest_turn()
                        .filter(|current| *current != turn)
                        .map(str::to_owned)
                {
                    // A bare message with this call ID can mirror the late
                    // result or belong to a different invocation in this turn.
                    self.kimi_wire.late_tool_results.insert(id.clone(), current);
                }
                emit.then(|| {
                    tool_result(
                        &id,
                        turn,
                        parent_uuid,
                        event["result"]["output"].clone(),
                        event["result"]["isError"] == true,
                        KimiToolKind::Result,
                    )
                })
            }
            _ => None,
        }
    }

    fn kimi_message(
        &mut self,
        message: &Value,
        meta: &Value,
        envelope: &Value,
        index: u64,
        context: bool,
        capture: Capture,
    ) -> Option<Event> {
        match message["role"].as_str()? {
            // Agent messages mirror turn.prompt. Context-only streams can have
            // genuine user messages as well as injected context with role "user".
            "user" if context && message["origin"]["kind"] == "user" => {
                let id = string(message, "id");
                self.kimi_wire.last_turn = id.clone().or_else(|| Some(index.to_string()));
                Some(Event {
                    role: "user",
                    id,
                    content: text_content(&message["content"]),
                    ..Default::default()
                })
            }
            "assistant" => {
                let id = string(meta, "messageId").or_else(|| string(message, "id"));
                let model = string(&meta["model"], "model").or_else(|| self.model.clone());
                let usage = token_usage(&meta["usage"]);
                if let Some(step) = &self.kimi_wire.step {
                    let allow_snapshot = capture == Capture::History || step.full_output;
                    if id.is_some() && step.message_id == id {
                        let mut event = step.response(model);
                        if allow_snapshot {
                            let content = text_content(&message["content"]);
                            if !content.is_null() {
                                event.content = content;
                            }
                        }
                        if !usage.is_null() {
                            event.usage = usage;
                        }
                        return (!event.content.is_null() || !event.usage.is_null())
                            .then_some(event);
                    }
                    if !allow_snapshot && (id.is_none() || step.message_id.is_none()) {
                        // An unpaired snapshot can still contain the skipped beginning of this step.
                        return None;
                    }
                }
                if capture == Capture::Live && !context && self.kimi_wire.skipped_history {
                    // An unpaired Agent message may mirror a step from before the capture boundary.
                    return None;
                }
                Some(Event {
                    role: "assistant",
                    id: id.map(|id| format!("message:{id}")),
                    turn: self.kimi_wire.turn.clone(),
                    content: text_content(&message["content"]),
                    model,
                    usage,
                    ..Default::default()
                })
            }
            "tool" => {
                let id = string(message, "toolCallId")?;
                let parent_uuid =
                    string(meta, "parentUuid").or_else(|| string(message, "parentUuid"));
                let raw_turn = string(meta, "turnId")
                    .or_else(|| string(envelope, "turnId"))
                    .or_else(|| string(message, "turnId"));
                let (turn, identified) =
                    self.kimi_result_turn(&id, parent_uuid.as_deref(), raw_turn, index);
                if !identified && self.kimi_wire.late_tool_results.get(&id) == Some(&turn) {
                    return None;
                }
                Some(tool_result(
                    &id,
                    turn,
                    parent_uuid,
                    text_content(&message["content"]),
                    message["isError"] == true,
                    KimiToolKind::Mirror,
                ))
            }
            _ => None,
        }
    }

    fn kimi_tool_turn(&self, raw: Option<String>, index: u64) -> String {
        let wire = &self.kimi_wire;
        raw.as_ref()
            .and_then(|id| wire.loop_turns.get(id).cloned())
            .or_else(|| wire.turn.clone())
            .or(raw)
            .or_else(|| wire.last_turn.clone())
            .or_else(|| (!self.turn.is_empty()).then(|| self.turn.clone()))
            .unwrap_or_else(|| format!("tool:{index}"))
    }

    fn kimi_result_turn(
        &self,
        id: &str,
        parent_uuid: Option<&str>,
        raw_turn: Option<String>,
        index: u64,
    ) -> (String, bool) {
        let wire = &self.kimi_wire;
        let identified = parent_uuid
            .and_then(|uuid| wire.tool_calls.get(uuid))
            .filter(|call| call.id == id)
            .map(|call| &call.turn)
            .or_else(|| raw_turn.as_ref().and_then(|turn| wire.loop_turns.get(turn)));
        match identified {
            Some(turn) => (turn.clone(), true),
            None => (self.kimi_tool_turn(raw_turn, index), false),
        }
    }
}

fn tool_result(
    id: &str,
    turn: String,
    parent_uuid: Option<String>,
    output: Value,
    is_error: bool,
    kind: KimiToolKind,
) -> Event {
    Event {
        role: "tool",
        kimi_tool: Some(kind),
        id: Some(format!("tool-result:{id}")),
        turn: Some(turn),
        parent: Some(format!("tool-call:{id}")),
        content: output,
        metadata: json!({"toolCallId":id,"parentUuid":parent_uuid,"wireToolResult":true}),
        error: is_error.then(|| "Tool failed".to_owned()),
        ..Default::default()
    }
}

impl Wire {
    fn retain_late_results(&mut self, turn: Option<&str>) {
        self.late_tool_results
            .retain(|_, receiver| Some(receiver.as_str()) == turn);
    }

    pub(super) fn latest_turn(&self) -> Option<&str> {
        self.turn.as_deref().or(self.last_turn.as_deref())
    }

    fn remember_loop_turn(&mut self, event: &Value, turn: &str) {
        if let Some(raw_turn) = string(event, "turnId") {
            self.loop_turns
                .entry(raw_turn)
                .or_insert_with(|| turn.to_owned());
        }
    }

    pub(super) fn unverified() -> Self {
        Self {
            skipped_history: true,
            ..Self::default()
        }
    }

    fn step(&mut self, id: String, turn: Option<String>, time: i64) -> &mut Step {
        if self.step.as_ref().is_none_or(|step| step.id != id) {
            self.step = Some(Step {
                id,
                turn,
                start_ns: time,
                ..Default::default()
            });
        }
        self.step.as_mut().expect("initialized step")
    }
}

impl Step {
    fn generation(&self, model: Option<String>) -> Option<Event> {
        (!self.output.is_empty() || !self.usage.is_null()).then(|| self.response(model))
    }

    fn response(&self, model: Option<String>) -> Event {
        Event {
            role: "assistant",
            id: Some(format!("step:{}", self.id)),
            observation_alias: self.message_id.as_ref().map(|id| format!("message:{id}")),
            turn: self.turn.clone(),
            start_ns: Some(self.start_ns),
            content: if self.output.is_empty() {
                Value::Null
            } else {
                json!(self.output)
            },
            model,
            usage: self.usage.clone(),
            ..Default::default()
        }
    }
}

fn text_content(value: &Value) -> Value {
    match value {
        Value::String(_) => value.clone(),
        Value::Array(parts) => {
            let visible: Vec<_> = parts.iter().filter(|part| part["type"] == "text").collect();
            if visible.is_empty() {
                Value::Null
            } else {
                json!(visible)
            }
        }
        _ => Value::Null,
    }
}

fn token_usage(value: &Value) -> Value {
    let Some(tokens) = value.as_object().filter(|tokens| !tokens.is_empty()) else {
        return Value::Null;
    };
    let count = |name| tokens.get(name).and_then(Value::as_i64).unwrap_or_default();
    let cached = count("inputCacheRead");
    let cache_write = count("inputCacheCreation");
    json!({
        "input": count("inputOther").saturating_add(cached).saturating_add(cache_write),
        "output": count("output"),
        "input_cached": cached,
        "input_cache_write": cache_write,
    })
}
