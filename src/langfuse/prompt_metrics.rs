use super::tracing::aggregate_scores;
use crate::{
    model::{Observation, cost_total, iso, parse_time},
    resources::string_list,
    store::Store,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn version_metrics(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let ids: BTreeSet<_> = string_list(&input["promptIds"]).into_iter().collect();
    if ids.len() > 500 {
        bail!("Choose up to 500 prompt versions");
    }
    if ids.is_empty() {
        return Ok(json!([]));
    }
    let from = parse_time(&input["fromTimestamp"]);
    let to = parse_time(&input["toTimestamp"]);
    if from.zip(to).is_some_and(|(from, to)| from >= to) {
        bail!("Start time must be before end time");
    }
    let versions = store
        .resources(project, "prompts")?
        .into_iter()
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            ids.contains(id).then_some((
                (row["name"].as_str()?.to_owned(), row["version"].as_i64()?),
                id.to_owned(),
            ))
        })
        .collect::<BTreeMap<_, _>>();
    let (observations, _) =
        store.observations(project, None, Some("GENERATION"), i64::MAX as usize, 0)?;
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for observation in observations {
        if from.is_some_and(|from| from > observation.start_ns)
            || to.is_some_and(|to| to <= observation.start_ns)
        {
            continue;
        }
        if let Some((name, version)) = observation
            .prompt_name
            .clone()
            .zip(observation.prompt_version)
            && let Some(id) = versions.get(&(name, version))
        {
            groups
                .entry((std::cmp::Reverse(version), id))
                .or_default()
                .push(observation);
        }
    }
    if groups.is_empty() {
        return Ok(json!([]));
    }
    let mut scores = BTreeMap::<_, Vec<_>>::new();
    for score in store.scores(project, None, None, i64::MAX as usize, 0)?.0 {
        if let Some(trace) = score["traceId"].as_str() {
            let key = (
                trace.to_owned(),
                score["observationId"].as_str().map(str::to_owned),
            );
            scores.entry(key).or_default().push(score);
        }
    }
    let mut metrics = Vec::with_capacity(groups.len());
    for ((_, id), rows) in groups {
        let spans = rows
            .iter()
            .map(|row| (row.trace_id.clone(), Some(row.id.clone())));
        let traces = rows
            .iter()
            .map(|row| (row.trace_id.clone(), None))
            .collect::<BTreeSet<_>>();
        let related = |key| scores.get(&key).into_iter().flatten().cloned();
        metrics.push(json!({
            "id":id,"observationCount":rows.len().to_string(),
            "firstUsed":rows.iter().map(|row| row.start_ns).min().map(iso),
            "lastUsed":rows.iter().map(|row| row.start_ns).max().map(iso),
            "medianInputTokens":median(rows.iter().map(|row| tokens(row, "input"))),
            "medianOutputTokens":median(rows.iter().map(|row| tokens(row, "output"))),
            "medianTotalCost":median(rows.iter().map(|row| cost_total(&row.cost).unwrap_or_default())),
            "medianLatency":median(rows.iter().map(|row| row.end_ns.saturating_sub(row.start_ns) as f64 / 1_000_000.0)),
            "observationScores":aggregate_scores(spans.flat_map(related).collect()),
            "traceScores":aggregate_scores(traces.into_iter().flat_map(related).collect()),
        }));
    }
    Ok(json!(metrics))
}

fn tokens(observation: &Observation, direction: &str) -> f64 {
    observation
        .usage
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.contains(direction))
        .filter_map(|(_, value)| value.as_f64())
        .sum()
}

fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut sorted = values.collect::<Vec<_>>();
    sorted.sort_unstable_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied()
}
