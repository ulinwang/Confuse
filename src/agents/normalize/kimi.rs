use super::{Event, Session, string};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
    prompt: Option<String>,
    step: Option<Step>,
    #[serde(default = "unknown_history")]
    skipped_history: bool,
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
                self.kimi_wire = Wire {
                    turn: string(line, "turnId"),
                    skipped_history: self.kimi_wire.skipped_history,
                    ..Default::default()
                };
                None
            }
            "turn.prompt" => {
                let prompt = string(line, "promptId").unwrap_or_else(|| index.to_string());
                let turn = string(line, "turnId")
                    .or_else(|| self.kimi_wire.turn.clone())
                    .unwrap_or_else(|| format!("prompt:{prompt}"));
                let prompt = format!("prompt:{prompt}");
                self.kimi_wire.turn = Some(turn.clone());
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
                (emit && (prompt.is_some() || self.turn == turn)).then_some(Event {
                    role: "turn_end",
                    turn: Some(turn),
                    ..Default::default()
                })
            }
            "context.append_loop_event" => self.kimi_loop(&line["event"], time, capture),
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
                false,
                capture,
            ),
            "context.append_message" if self.kimi_wire.turn.is_none() => {
                self.kimi_message(&line["message"], &Value::Null, true, capture)
            }
            _ => None,
        }
    }

    fn kimi_loop(&mut self, event: &Value, time: i64, capture: Capture) -> Option<Event> {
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
            // Baseline reads retain the turn and step IDs without importing content or usage.
            _ if !emit => None,
            "tool.call" => {
                let id = string(event, "toolCallId")?;
                let parent = string(event, "stepUuid")
                    .map(|uuid| format!("step:{uuid}"))
                    .filter(|id| self.entry_turns.contains_key(id))
                    .or_else(|| self.kimi_wire.prompt.clone());
                Some(Event {
                    role: "tool",
                    id: Some(format!("tool-call:{id}")),
                    turn,
                    parent,
                    label: string(event, "name"),
                    input: event.get("args").or_else(|| event.get("argsRaw")).cloned(),
                    metadata: json!({"toolCallId":id}),
                    ..Default::default()
                })
            }
            "tool.result" => Some(self.kimi_tool_result(
                &string(event, "toolCallId")?,
                event["result"]["output"].clone(),
                event["result"]["isError"] == true,
            )),
            _ => None,
        }
    }

    fn kimi_message(
        &mut self,
        message: &Value,
        meta: &Value,
        context: bool,
        capture: Capture,
    ) -> Option<Event> {
        match message["role"].as_str()? {
            // Agent messages mirror turn.prompt. Context-only streams can have
            // genuine user messages as well as injected context with role "user".
            "user" if context && message["origin"]["kind"] == "user" => Some(Event {
                role: "user",
                id: string(message, "id"),
                content: text_content(&message["content"]),
                ..Default::default()
            }),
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
                let turn = self
                    .kimi_wire
                    .turn
                    .as_ref()
                    .or_else(|| (!self.turn.is_empty()).then_some(&self.turn));
                if turn.is_some_and(|turn| {
                    self.entry_turns.get(&format!("tool-result:{id}")) == Some(turn)
                }) {
                    return None;
                }
                let mut result = self.kimi_tool_result(
                    &id,
                    text_content(&message["content"]),
                    message["isError"] == true,
                );
                if let Some(turn) = turn {
                    result.parent = result
                        .parent
                        .filter(|parent| self.entry_turns.get(parent) == Some(turn));
                    result.turn = Some(turn.clone());
                }
                Some(result)
            }
            _ => None,
        }
    }

    fn kimi_tool_result(&self, id: &str, output: Value, is_error: bool) -> Event {
        let call = format!("tool-call:{id}");
        let parent = self.entry_turns.contains_key(&call).then_some(call);
        Event {
            role: "tool",
            id: Some(format!("tool-result:{id}")),
            turn: if parent.is_none() {
                self.kimi_wire.turn.clone()
            } else {
                None
            },
            parent,
            content: output,
            metadata: json!({"toolCallId":id}),
            error: is_error.then(|| "Tool failed".to_owned()),
            ..Default::default()
        }
    }
}

impl Wire {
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
