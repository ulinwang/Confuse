//! A single trace selection policy for live runs, estimates and previews.
use super::{DAY, NANOS};
use crate::{
    model::{Trace, TraceFilter, parse_time, stable_id},
    resources::string_list,
    shared::query::includes,
    store::Store,
};
use anyhow::Result;
use serde_json::{Value, json};

pub(super) fn matches_trace(
    store: &Store,
    project: &str,
    trace: &Trace,
    filters: &Value,
) -> Result<bool> {
    let public = trace.public();
    if includes(&public, filters) {
        return Ok(true);
    }
    let rows = store
        .observations(project, Some(&trace.id), None, 10_000, 0)?
        .0;
    Ok(rows.iter().any(|observation| {
        let mut fields = public.clone();
        if let (Some(base), Some(observed)) = (
            fields.as_object_mut(),
            observation.public(project).as_object(),
        ) {
            base.extend(observed.clone());
            base.insert("name".to_owned(), json!(trace.name));
            base.insert("observationName".to_owned(), json!(observation.name));
        }
        includes(&fields, filters)
    }))
}

pub(crate) fn trace_content(store: &Store, project: &str, trace: &Trace) -> Result<Option<String>> {
    let (rows, _) = store.observations(project, Some(&trace.id), Some("GENERATION"), 512, 0)?;
    let conversation: Vec<_> = rows
        .into_iter()
        .filter(|row| !row.input.is_null() && !row.output.is_null())
        .map(|row| {
            json!({"input":row.input,"output":row.output,"model":row.model,"status":row.status_message})
        })
        .collect();
    Ok((!conversation.is_empty()).then(|| {
        let message = json!({
            "name":trace.name,"traceInput":trace.input,"traceOutput":trace.output,"conversation":conversation
        });
        truncate(&message.to_string(), 64_000).to_owned()
    }))
}

pub(super) fn select(store: &Store, project: &str, map: &Value, now: i64) -> Result<Vec<Trace>> {
    let from = map
        .get("fromTimestamp")
        .and_then(parse_time)
        .unwrap_or(now - 30 * DAY);
    let to = map.get("toTimestamp").and_then(parse_time).unwrap_or(now);
    let filter = TraceFilter {
        from: Some(from),
        to: Some(to),
        source: map["source"].as_str().filter(|value| !value.is_empty()),
        ..Default::default()
    };
    let sample = map["sample"].as_u64().unwrap_or(100);
    let maturity = if map["mode"] == "live" {
        map["readinessSeconds"].as_i64().unwrap_or(300) * NANOS
    } else {
        0
    };
    let mut result = Vec::new();
    let mut offset = 0;
    loop {
        let (rows, total) = store.traces(project, &filter, 250, offset)?;
        offset += rows.len();
        for trace in rows {
            let rank =
                u64::from_str_radix(&stable_id(&[&trace.id], 4), 16).unwrap_or_default() % 100;
            if rank < sample
                && trace.received_ns <= now.saturating_sub(maturity)
                && matches_trace(store, project, &trace, &map["filters"])?
            {
                result.push(trace);
            }
        }
        if offset >= total {
            break;
        }
    }
    Ok(result)
}

pub(super) fn truncate(value: &str, max: usize) -> &str {
    &value[..value.floor_char_boundary(value.len().min(max))]
}

pub fn estimate(store: &Store, project: &str, map: &Value, now: i64) -> Result<Value> {
    let selected = select(store, project, map, now)?;
    let facets = string_list(&map["facetIds"]).len();
    let mut traces = 0;
    let mut bytes = 0;
    for trace in selected {
        let observations = store
            .observations(project, Some(&trace.id), Some("GENERATION"), 512, 0)?
            .0;
        let input_bytes = observations
            .iter()
            .filter(|observation| !observation.input.is_null() && !observation.output.is_null())
            .map(|row| row.input.to_string().len() + row.output.to_string().len())
            .sum::<usize>();
        if input_bytes > 0 {
            traces += 1;
            bytes += input_bytes;
        }
    }
    let configured = |name: &str| -> Result<Option<Value>> {
        if let Some(id) = map[name].as_str() {
            store.resource(project, "llm-connections", id)
        } else {
            Ok(None)
        }
    };
    let summary = configured("summaryProvider")?;
    let embedding = configured("embeddingProvider")?;
    let calls = traces * facets;
    let summary_prices = summary.as_ref().and_then(|price| {
        price["priceInput"]
            .as_f64()
            .zip(price["priceOutput"].as_f64())
    });
    let embedding_price = embedding
        .as_ref()
        .and_then(|price| price["priceInput"].as_f64());
    let input_tokens = bytes.div_ceil(4) * facets + calls * 200;
    let output_tokens = calls * 32;
    let estimate_usd = summary_prices
        .zip(embedding_price)
        .map(|((input, output), embedding)| {
            (input_tokens as f64 * input + output_tokens as f64 * (output + embedding))
                / 1_000_000.0
        });
    Ok(json!({
        "eligibleTraces":traces,"summaryCalls":calls,"embeddingCalls":calls,"estimatedUsd":estimate_usd,
        "inputTokens":input_tokens,"outputTokens":output_tokens,"embeddingTokens":output_tokens,
        "summaryPriced":summary_prices.is_some(),"embeddingPriced":embedding_price.is_some(),
    }))
}
