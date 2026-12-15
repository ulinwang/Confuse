use super::pricing;
use crate::{
    model::{Observation, Record, Trace, now_ns, stable_id},
    store::Store,
};
use anyhow::Result;
use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use uuid::Uuid;

fn completion_span(trace: &str) -> String {
    stable_id(&[trace, "completion"], 8)
}

// A provider may finish successfully before its caller rejects the result.
// Update only the original completion, retaining its usage, pricing and output.
// An execution trace that was itself deleted must stay deleted.
pub(crate) fn reject_completion(
    tx: &Transaction<'_>,
    project: &str,
    trace: &str,
    reason: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE observations SET data=json_set(data,'$.level','ERROR','$.status_message',?4)
         WHERE project=?1 AND trace=?2 AND id=?3 AND json_extract(data,'$.level')='DEFAULT'",
        params![project, trace, completion_span(trace), reason],
    )?;
    Ok(())
}

pub fn record_completion(store: &Store, project: &str, record: Completion) -> Result<String> {
    let entry = prepare_completion(store, project, record)?;
    store.ingest(project, std::slice::from_ref(&entry))?;
    Ok(entry.trace.id)
}

// Experiments publish the trace, its reference answer and the right to
// evaluate it in one transaction. Pricing reads happen before that transaction.
pub(crate) fn prepare_completion(
    store: &Store,
    project: &str,
    record: Completion,
) -> Result<Record> {
    let id = stable_id(&[&Uuid::new_v4().to_string()], 16);
    let span = completion_span(&id);
    let end = now_ns();
    let trace = Trace {
        id: id.clone(),
        name: record.name.clone(),
        source: record.source.to_owned(),
        environment: record.environment.unwrap_or("default").to_owned(),
        input: record.input.clone(),
        output: record.output.clone(),
        metadata: record.metadata.clone(),
        start_ns: record.start,
        end_ns: end,
        received_ns: end,
        ..Default::default()
    };
    let mut obs = Observation {
        id: span,
        trace_id: id.clone(),
        kind: if let Some(kind) = record.observation_kind {
            kind
        } else if record.name == "embeddings" {
            "EMBEDDING"
        } else {
            "GENERATION"
        }
        .to_owned(),
        name: record.name,
        model: record.model,
        level: if record.error.is_some() {
            "ERROR"
        } else {
            "DEFAULT"
        }
        .to_owned(),
        status_message: record.error,
        environment: trace.environment.clone(),
        input: record.input,
        output: record.output,
        metadata: record.metadata,
        model_parameters: record.model_parameters,
        usage: record.usage,
        prompt_name: record.prompt_name,
        prompt_version: record.prompt_version,
        start_ns: record.start,
        end_ns: end,
        ..Default::default()
    };
    pricing::apply(store, project, &mut obs)?;
    Ok(Record {
        trace,
        observation: Some(obs),
        root: true,
    })
}

#[derive(Default)]
pub struct Completion {
    pub source: &'static str,
    pub environment: Option<&'static str>,
    pub observation_kind: Option<&'static str>,
    pub name: String,
    pub model: Option<String>,
    pub input: Value,
    pub output: Value,
    pub usage: Value,
    pub metadata: Value,
    pub model_parameters: Value,
    pub error: Option<String>,
    pub start: i64,
    pub prompt_name: Option<String>,
    pub prompt_version: Option<i64>,
}

// Only call for requests whose content may be recorded. Keep named arguments
// for evaluators independently of the provider's serialized message format.
pub(crate) fn capture_chat_tools(metadata: &mut Value, tools: &Value, calls: &Value) {
    if let Some(tools) = tools.as_array() {
        metadata["tools"] = json!(tools);
    }
    let Some(calls) = calls.as_array() else {
        return;
    };
    metadata["toolCalls"] = Value::Array(
        calls
            .iter()
            .enumerate()
            .filter_map(|(index, call)| {
                let function = &call["function"];
                let name = function["name"].as_str()?;
                let raw = &function["arguments"];
                let arguments = raw
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or_else(|| raw.clone());
                Some(json!({
                    "id":call["id"], "type":"function", "name":name, "arguments":arguments,
                    "index":call["index"].as_u64().unwrap_or(index as u64),
                }))
            })
            .collect(),
    );
}
