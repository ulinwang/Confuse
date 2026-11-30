use super::{Event, Session, string};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

const MAX_OUTPUT: usize = 512_000;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Wire {
    turn: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    step: Option<Step>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Step {
    id: String,
    turn: Option<String>,
    start_ns: i64,
    output: String,
    usage: Value,
    ended: bool,
    message_id: Option<String>,
}

pub(super) fn session_id(stream: &str) -> &str {
    Path::new(stream)
        .ancestors()
        .nth(2)
        .filter(|directory| directory.ends_with("agents"))
        .and_then(Path::parent)
        .and_then(Path::to_str)
        .filter(|directory| !directory.is_empty())
        .unwrap_or(stream)
}

impl Session {
    pub(super) fn kimi_wire(&mut self, line: &Value, index: u64, time: i64) -> Option<Event> {
        match line["type"].as_str()? {
            "agent.turn.started" => {
                self.kimi_wire = Wire {
                    turn: string(line, "turnId"),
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
                self.kimi_wire.prompt = Some(prompt.clone());
                self.kimi_wire.step = None;
                Some(Event {
                    role: "user",
                    id: Some(prompt),
                    turn: Some(turn),
                    content: text_content(&line["input"]),
                    ..Default::default()
                })
            }
            "turn.ended" | "agent.turn.ended" => {
                self.kimi_wire.prompt = None;
                Some(Event {
                    role: "turn_end",
                    turn: Some(self.kimi_wire.turn.take()?),
                    ..Default::default()
                })
            }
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
            "context.append_loop_event" => self.kimi_loop(&line["event"], time),
            "agent.message.appended" => {
                self.kimi_message(&line["message"]["message"], &line["message"]["meta"], false)
            }
            "context.append_message" if self.kimi_wire.turn.is_none() => {
                self.kimi_message(&line["message"], &Value::Null, true)
            }
            _ => None,
        }
    }

    fn kimi_loop(&mut self, event: &Value, time: i64) -> Option<Event> {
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
                    ..Default::default()
                });
                None
            }
            "content.part" if event["part"]["type"] == "text" => {
                let delta = event["part"]["text"].as_str()?;
                let step = self.kimi_wire.step(string(event, "stepUuid")?, turn, time);
                if step.output.len() + delta.len() <= MAX_OUTPUT {
                    step.output.push_str(delta);
                }
                step.generation(self.model.clone())
            }
            "step.end" => {
                let step = self.kimi_wire.step(string(event, "uuid")?, turn, time);
                if let Some(tokens) = event.get("usage") {
                    step.usage = token_usage(tokens);
                }
                step.ended = true;
                step.message_id = string(event, "messageId");
                step.generation(self.model.clone())
            }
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

    fn kimi_message(&mut self, message: &Value, meta: &Value, context: bool) -> Option<Event> {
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
                let content = text_content(&message["content"]);
                let usage = token_usage(&meta["usage"]);
                if let Some(step) = self
                    .kimi_wire
                    .step
                    .as_ref()
                    .filter(|step| id.is_some() && step.message_id == id)
                {
                    let mut event = step.generation(model.clone()).unwrap_or_else(|| Event {
                        role: "assistant",
                        id: Some(format!("step:{}", step.id)),
                        turn: step.turn.clone(),
                        start_ns: Some(step.start_ns),
                        model,
                        ..Default::default()
                    });
                    if !content.is_null() {
                        event.content = content;
                    }
                    if !usage.is_null() {
                        event.usage = usage;
                    }
                    return Some(event);
                }
                Some(Event {
                    role: "assistant",
                    id: id.map(|id| format!("message:{id}")),
                    turn: self.kimi_wire.turn.clone(),
                    content,
                    model,
                    usage,
                    ..Default::default()
                })
            }
            "tool" => {
                let id = string(message, "toolCallId")?;
                if self.entry_turns.contains_key(&format!("tool-result:{id}")) {
                    return None;
                }
                Some(self.kimi_tool_result(
                    &id,
                    text_content(&message["content"]),
                    message["isError"] == true,
                ))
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
        if self.output.is_empty() && self.usage.is_null() {
            return None;
        }
        Some(Event {
            role: "assistant",
            id: Some(format!("step:{}", self.id)),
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
        })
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
