use crate::shared::query::{includes, paginate};
use crate::{
    model::{Trace, TraceFilter, cost_total, iso, usage_total},
    resources::string_list,
    shared::required,
    store::Store,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let traces = store
        .traces(project, &TraceFilter::default(), i64::MAX as usize, 0)?
        .0;
    if matches!(name, "users.hasAny" | "users.hasAnyFromEvents") {
        return Ok(json!(traces.iter().any(|trace| {
            trace
                .user_id
                .as_ref()
                .is_some_and(|value| !value.is_empty())
        })));
    }
    let is_list = matches!(name, "users.all" | "users.allFromEvents");
    let metrics = matches!(name, "users.metrics" | "users.metricsFromEvents");
    let user = if is_list || metrics {
        None
    } else {
        Some(required(input, "userId")?)
    };
    let requested = string_list(&input["userIds"]);
    if requested.len() > 500 {
        bail!("Choose up to 500 users");
    }
    let search = input["searchQuery"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let mut groups = BTreeMap::<&str, Vec<&Trace>>::new();
    for trace in &traces {
        if let Some(id) = trace.user_id.as_deref().filter(|id| !id.is_empty())
            && user.is_none_or(|user| user == id)
            && (!metrics || requested.iter().any(|value| value == id))
            && (search.is_empty() || id.to_lowercase().contains(&search))
            && includes(&trace.public(), &input["filter"])
        {
            groups.entry(id).or_default().push(trace);
        }
    }
    if is_list {
        let total = groups.len();
        let mut rows = groups
            .into_iter()
            .map(|(id, traces)| (id, traces.len()))
            .collect::<Vec<_>>();
        rows.sort_by_key(|(id, count)| (std::cmp::Reverse(*count), *id));
        return Ok(json!({"totalUsers":total,"users":paginate(
            rows.into_iter().map(|(id,count)|json!({"userId":id,"totalTraces":count.to_string()})).collect(),
            input
        )?}));
    }
    let ids = groups
        .values()
        .flatten()
        .map(|trace| trace.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut span_totals = BTreeMap::<String, Totals>::new();
    for span in store
        .observations(project, None, None, i64::MAX as usize, 0)?
        .0
    {
        if ids.contains(span.trace_id.as_str()) {
            let total = span_totals.entry(span.trace_id).or_default();
            total.count += 1;
            total.input = total
                .input
                .saturating_add(span.usage["input"].as_i64().unwrap_or_default());
            total.output = total
                .output
                .saturating_add(span.usage["output"].as_i64().unwrap_or_default());
            total.tokens = total
                .tokens
                .saturating_add(usage_total(&span.usage).unwrap_or_default());
            total.cost += cost_total(&span.cost).unwrap_or_default();
        }
    }
    if let Some(user) = user {
        return Ok(user_metrics(
            user,
            groups.get(user).map(Vec::as_slice).unwrap_or_default(),
            &span_totals,
            false,
        ));
    }
    Ok(json!(
        groups
            .into_iter()
            .map(|(id, traces)| user_metrics(id, &traces, &span_totals, true))
            .collect::<Vec<_>>()
    ))
}

#[derive(Default)]
struct Totals {
    input: i64,
    output: i64,
    tokens: i64,
    count: u64,
    cost: f64,
}

fn user_metrics(
    user: &str,
    traces: &[&Trace],
    spans: &BTreeMap<String, Totals>,
    bigint: bool,
) -> Value {
    let mut total = Totals::default();
    for span in traces.iter().filter_map(|trace| spans.get(&trace.id)) {
        total.input = total.input.saturating_add(span.input);
        total.output = total.output.saturating_add(span.output);
        total.tokens = total.tokens.saturating_add(span.tokens);
        total.count = total.count.saturating_add(span.count);
        total.cost += span.cost;
    }
    let mut row = json!({"userId":user,
        "firstTrace":traces.iter().map(|trace|trace.start_ns).min().map(iso),
        "lastTrace":traces.iter().map(|trace|trace.start_ns).max().map(iso),
        "sumCalculatedTotalCost":total.cost,
        "totalTraces":traces.len(),
        "totalPromptTokens":total.input,"totalCompletionTokens":total.output,"totalTokens":total.tokens,
        "totalObservations":total.count,
    });
    if bigint {
        row["environment"] = json!(traces.first().map(|trace| trace.environment.as_str()));
        for key in [
            "totalTraces",
            "totalPromptTokens",
            "totalCompletionTokens",
            "totalTokens",
            "totalObservations",
        ] {
            row[key] = json!(row[key].to_string());
        }
    }
    row
}

pub(crate) fn bigint_fields(name: &str, data: &Value) -> Vec<String> {
    if matches!(name, "users.all" | "users.allFromEvents") {
        return (0..data["users"].as_array().map_or(0, Vec::len))
            .map(|index| format!("users.{index}.totalTraces"))
            .collect();
    }
    if matches!(name, "users.metrics" | "users.metricsFromEvents") {
        return (0..data.as_array().map_or(0, Vec::len))
            .flat_map(|index| {
                [
                    "totalTraces",
                    "totalPromptTokens",
                    "totalCompletionTokens",
                    "totalTokens",
                    "totalObservations",
                ]
                .into_iter()
                .map(move |key| format!("{index}.{key}"))
            })
            .collect();
    }
    Vec::new()
}
