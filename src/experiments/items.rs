use crate::{
    model::{Observation, cost_total, iso, seconds},
    resources::string_list,
    store::Store,
};
use crate::{
    observability::projections::observation,
    scores::aggregate_scores,
    shared::query::{includes, paginate},
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) fn request(store: &Store, project: &str, input: &Value, name: &str) -> Result<Value> {
    let baseline = input["baseExperimentId"].as_str();
    let comparisons = string_list(&input["compExperimentIds"]);
    let ids = string_list(&input["itemIds"]);
    let io = name == "experiments.batchIO";
    if comparisons.len() > 20 || ids.len() > 500 {
        bail!("Too many comparison runs or items");
    }
    let cap = input["ioCharLimit"]
        .as_u64()
        .unwrap_or(1000)
        .clamp(1, 10_000) as usize;
    let filters = input["filterByExperiment"].as_array();
    let mut groups = BTreeMap::<String, Vec<Value>>::new();
    for item in store.resources(project, "experiment-items")? {
        let (Some(item_id), Some(run_id), Some(trace_id)) = (
            item["datasetItemId"].as_str(),
            item["experimentId"].as_str(),
            item["traceId"].as_str(),
        ) else {
            continue;
        };
        if (baseline != Some(run_id) && !comparisons.iter().any(|id| id == run_id))
            || (io && !ids.iter().any(|id| id == item_id))
        {
            continue;
        }
        let Some(trace) = store.trace(project, trace_id)? else {
            continue;
        };
        let pinned = item["observationId"].as_str();
        let Some(observation) = result_observation(store, project, trace_id, pinned)? else {
            continue;
        };
        if io {
            let output = if pinned == Some(observation.id.as_str()) {
                &observation.output
            } else {
                &trace.output
            };
            groups.entry(item_id.to_owned()).or_default().push(json!({
                "experimentId":run_id,"traceId":trace_id,"observationId":observation.id,
                "input":display(item.get("input").unwrap_or(&trace.input),cap),
                "expectedOutput":display(&item["expectedOutput"],cap),
                "output":display(item.get("output").unwrap_or(output),cap),
            }));
            continue;
        }
        let scores = store
            .scores(project, Some(trace_id), None, i64::MAX as usize, 0)?
            .0;
        let (observation_scores, trace_scores): (Vec<_>, Vec<_>) = scores
            .into_iter()
            .filter(|row| row["observationId"].is_null() || row["observationId"] == observation.id)
            .partition(|row| row["observationId"].is_string());
        let output = json!({
            "experimentId":run_id,"traceId":trace_id,"observationId":observation.id,
            "level":observation.level,"startTime":iso(observation.start_ns),
            "totalCost":cost_total(&observation.cost),"latencyMs":seconds(observation.start_ns,observation.end_ns)*1000.0,
            "observationScores":aggregate_scores(observation_scores),"traceScores":aggregate_scores(trace_scores),
        });
        if filters.is_none_or(|filters| {
            filters
                .iter()
                .filter(|filter| filter["experimentId"] == run_id)
                .all(|filter| includes(&output, &filter["filters"]))
        }) {
            groups.entry(item_id.to_owned()).or_default().push(output);
        }
    }
    if io {
        return Ok(json!(ids.into_iter().map(|item_id| {
            let mut outputs = groups.remove(&item_id).unwrap_or_default();
            let reference = outputs.iter().find(|row| row["experimentId"].as_str() == baseline).or(outputs.first());
            let input = reference.map(|row| row["input"].clone());
            let expected = reference.map(|row| row["expectedOutput"].clone());
            for row in &mut outputs {
                if let Some(fields) = row.as_object_mut() {
                    fields.remove("input");
                    fields.remove("expectedOutput");
                }
            }
            json!({"itemId":item_id,"input":input,"expectedOutput":expected,"outputs":outputs})
        }).collect::<Vec<_>>()));
    }
    let items = groups
        .into_iter()
        .filter(|(_, rows)| {
            (input["itemVisibility"] == "all"
                || baseline.is_none()
                || rows
                    .iter()
                    .any(|row| row["experimentId"].as_str() == baseline))
                && filters.is_none_or(|filters| {
                    filters.iter().all(|filter| {
                        filter["filters"].as_array().is_none_or(Vec::is_empty)
                            || rows
                                .iter()
                                .any(|row| row["experimentId"] == filter["experimentId"])
                    })
                })
        })
        .map(|(id, rows)| json!({"itemId":id,"experiments":rows}))
        .collect::<Vec<_>>();
    if name == "experiments.itemsCount" {
        Ok(json!({"count":items.len()}))
    } else {
        Ok(json!({"data":paginate(items,input)?}))
    }
}

fn result_observation(
    store: &Store,
    project: &str,
    trace: &str,
    pinned: Option<&str>,
) -> Result<Option<Observation>> {
    if let Some(id) = pinned
        && let Some(row) = observation(store, project, trace, id)?
    {
        return Ok(Some(row));
    }
    let (rows, _) = store.observations(project, Some(trace), None, 10_000, 0)?;
    Ok(rows.into_iter().min_by_key(|row| {
        if row.kind == "GENERATION" {
            0
        } else if row.parent_id.is_none() {
            1
        } else {
            2
        }
    }))
}

fn display(data: &Value, cap: usize) -> Option<String> {
    (!data.is_null()).then(|| {
        data.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| data.to_string())
            .chars()
            .take(cap)
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agents::{Agent, Collector, Selection},
        api,
        model::{Record, now_ns},
        store::DEFAULT_PROJECT,
    };
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::fs;
    use tower::ServiceExt;

    #[tokio::test]
    async fn backfill_keeps_public_experiment_results_on_their_original_observation() {
        check_antigravity_comparison_repair("PLANNER_RESPONSE", false).await;
    }

    #[tokio::test]
    async fn antigravity_upgrade_pins_the_original_tool_observation() {
        check_antigravity_comparison_repair("GENERIC", false).await;
    }

    #[tokio::test]
    async fn antigravity_upgrade_prefers_the_original_generation_after_a_tool() {
        check_antigravity_comparison_repair("PLANNER_RESPONSE", true).await;
    }

    #[test]
    fn antigravity_upgrade_recovers_the_original_comparison_across_traces() {
        check_antigravity_split_comparison(LegacyBackfill::MovedAll);
    }

    #[test]
    fn antigravity_upgrade_recovers_comparison_when_a_tool_stays_on_the_old_trace() {
        check_antigravity_split_comparison(LegacyBackfill::ToolStays);
    }

    #[test]
    fn antigravity_upgrade_recovers_comparison_before_moving_the_remaining_tool() {
        check_antigravity_split_comparison(LegacyBackfill::ToolCanMove);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LegacyBackfill {
        MovedAll,
        ToolStays,
        ToolCanMove,
    }

    fn check_antigravity_split_comparison(backfill: LegacyBackfill) {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("test.sqlite");
        let profile = root.path().join("profile");
        let logs = profile.join("brain/conversation/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store.clone());
        let project = DEFAULT_PROJECT;
        let mut selection = Selection {
            agent: Agent::Antigravity,
            root: profile.clone(),
            history: false,
        };
        collector
            .select(project, std::slice::from_ref(&selection))
            .unwrap();
        let step = |index: u64, kind: &str, time: i64, content: &str| {
            json!({"step_index":index,"type":kind,"source":"MODEL","status":"DONE",
                "created_at":iso(time),"content":content})
        };
        let live = now_ns() + 2_000_000_000;
        let tool = step(11, "GENERIC", live, "recorded tool");
        let reply = step(
            13,
            "PLANNER_RESPONSE",
            live + 2_000_000_000,
            "recorded reply",
        );
        fs::write(&transcript, format!("{tool}\n{reply}\n")).unwrap();
        collector.update(project).unwrap();
        let (observations, count) = store.observations(project, None, None, 10, 0).unwrap();
        assert_eq!(count, 2);
        let original = &observations[1];
        assert_eq!(original.kind, "GENERATION");
        assert_eq!(original.trace_id, observations[0].trace_id);
        let previous = store.trace(project, &original.trace_id).unwrap().unwrap();
        let stale = json!({"id":"split-result","experimentId":"run","datasetItemId":"test-item",
            "traceId":previous.id,"output":"recorded result"});
        store
            .put_resource(project, "experiment-items", stale.clone())
            .unwrap();
        store
            .put_score(
                project,
                json!({"traceId":previous.id, "observationId":original.id,
            "name":"quality", "value":0.75}),
            )
            .unwrap();
        let input = json!({"baseExperimentId":"run","itemIds":["test-item"]});
        let comparisons = || request(&store, project, &input, "experiments.items").unwrap();
        assert_eq!(
            comparisons()["data"][0]["experiments"][0]["observationId"],
            original.id
        );

        let first_prompt = step(10, "USER_INPUT", live - 60_000_000_000, "first prompt");
        let second_time = live - 30_000_000_000;
        let second_prompt = step(12, "USER_INPUT", second_time, "second prompt");
        fs::write(
            &transcript,
            format!("{first_prompt}\n{tool}\n{second_prompt}\n{reply}\n"),
        )
        .unwrap();
        let other_logs = profile.join("brain/other-conversation/.system_generated/logs");
        fs::create_dir_all(&other_logs).unwrap();
        let unrelated = step(
            12,
            "PLANNER_RESPONSE",
            live + 1_000_000_000,
            "unrelated reply",
        );
        fs::write(
            other_logs.join("transcript.jsonl"),
            format!("{unrelated}\n"),
        )
        .unwrap();
        selection.history = true;
        collector.select(project, &[selection]).unwrap();
        collector.update(project).unwrap();
        let moved_tool = store
            .observation(project, &observations[0].id)
            .unwrap()
            .unwrap();
        let moved_reply = store.observation(project, &original.id).unwrap().unwrap();
        assert_ne!(moved_tool.trace_id, previous.id);
        assert_ne!(moved_reply.trace_id, previous.id);
        assert_ne!(moved_reply.trace_id, moved_tool.trace_id);

        // The old backfill moved the reply without pinning the experiment's observation.
        store
            .ingest(
                project,
                &[Record {
                    trace: previous.clone(),
                    observation: (backfill != LegacyBackfill::MovedAll)
                        .then(|| observations[0].clone()),
                    root: true,
                }],
            )
            .unwrap();
        store
            .put_resource(project, "experiment-items", stale)
            .unwrap();
        let legacy = rusqlite::Connection::open(&db).unwrap();
        if backfill != LegacyBackfill::MovedAll {
            legacy
                .execute(
                    "DELETE FROM observations WHERE project=?1 AND trace=?2 AND id=?3",
                    rusqlite::params![project, moved_tool.trace_id, moved_tool.id],
                )
                .unwrap();
            if backfill == LegacyBackfill::ToolStays {
                store.delete_trace(project, &moved_tool.trace_id).unwrap();
            }
            assert_eq!(
                comparisons()["data"][0]["experiments"][0]["observationId"],
                moved_tool.id
            );
            fs::write(&transcript, format!("{second_prompt}\n{reply}\n")).unwrap();
        }
        legacy
            .execute(
                "UPDATE agent_cursors SET data=json_set(data,'$.transcript_version',4)",
                [],
            )
            .unwrap();
        collector.update(project).unwrap();
        let repaired = comparisons();
        let result = &repaired["data"][0]["experiments"][0];
        assert_eq!(result["traceId"], moved_reply.trace_id);
        assert_eq!(result["observationId"], original.id);
        if backfill == LegacyBackfill::ToolStays {
            assert_eq!(
                store
                    .observation(project, &moved_tool.id)
                    .unwrap()
                    .unwrap()
                    .trace_id,
                previous.id
            );
        }
        assert_eq!(result["startTime"], iso(second_time));
        assert_eq!(result["latencyMs"], 32_000.0);
        assert_eq!(
            result["observationScores"]["quality-API-NUMERIC"]["average"],
            0.75
        );
        let io = request(&store, project, &input, "experiments.batchIO").unwrap();
        assert_eq!(io[0]["outputs"][0]["observationId"], original.id);
        assert_eq!(io[0]["outputs"][0]["output"], "recorded result");
    }

    async fn check_antigravity_comparison_repair(live_kind: &str, starts_with_tool: bool) {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("test.sqlite");
        let profile = root.path().join("profile");
        let logs = profile.join("brain/conversation/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let step = |index: u64, kind: &str, time: &str, content: &str| {
            json!({"step_index":index,"type":kind,"source":"MODEL","status":"DONE",
                "created_at":time,"content":content})
        };
        let old_time = "2026-09-01T12:00:00Z";
        let prompt = step(0, "USER_INPUT", old_time, "past prompt");
        let mut history = format!("{prompt}\n");
        if live_kind == "PLANNER_RESPONSE" {
            let earlier = step(9, "PLANNER_RESPONSE", old_time, "past reply");
            history.push_str(&format!("{earlier}\n"));
        }
        fs::write(&transcript, &history).unwrap();
        let store = Store::open(&db).unwrap();
        let collector = Collector::new(store.clone());
        let project = DEFAULT_PROJECT;
        let mut selection = Selection {
            agent: Agent::Antigravity,
            root: profile,
            history: false,
        };
        collector
            .select(project, std::slice::from_ref(&selection))
            .unwrap();
        collector.update(project).unwrap();
        let live_time = now_ns() + 2_000_000_000;
        let live = step(12, live_kind, &iso(live_time), "recorded reply");
        if starts_with_tool {
            let first = step(
                11,
                "GENERIC",
                &iso(live_time - 1_000_000_000),
                "tool output",
            );
            history.push_str(&format!("{first}\n"));
        }
        history.push_str(&format!("{live}\n"));
        if starts_with_tool {
            let last = step(
                13,
                "PLANNER_RESPONSE",
                &iso(live_time + 1_000_000_000),
                "later reply",
            );
            history.push_str(&format!("{last}\n"));
        }
        fs::write(&transcript, &history).unwrap();
        collector.update(project).unwrap();
        let (before, count) = store.observations(project, None, None, 20, 0).unwrap();
        assert_eq!(count, if starts_with_tool { 3 } else { 1 });
        let original = before
            .iter()
            .find(|row| row.metadata["stepIndex"] == 12)
            .unwrap();
        let previous = store.trace(project, &original.trace_id).unwrap().unwrap();
        store
            .put_score(
                project,
                json!({"traceId":previous.id, "observationId":original.id,
            "name":"quality", "value":0.75}),
            )
            .unwrap();
        let key = store.create_key(project, "sdk").unwrap();
        let credentials = STANDARD.encode(format!("{}:{}", key.public_key, key.secret_key));
        let mut fixture = json!({"id":"experiment-result","experimentId":"run","datasetItemId":"test-item",
            "traceId":original.trace_id,"output":"recorded result"});
        if starts_with_tool {
            fixture.as_object_mut().unwrap().remove("output");
        }
        let created = api::router(store.clone())
            .oneshot(
                Request::post("/api/public/experiment-items")
                    .header("authorization", format!("Basic {credentials}"))
                    .header("content-type", "application/json")
                    .body(Body::from(fixture.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        let input = json!({"baseExperimentId":"run","itemIds":["test-item"]});
        let comparisons = || request(&store, project, &input, "experiments.items").unwrap();
        assert_eq!(
            comparisons()["data"][0]["experiments"][0]["traceId"],
            previous.id
        );
        assert_eq!(
            comparisons()["data"][0]["experiments"][0]["observationId"],
            original.id
        );

        selection.history = true;
        collector.select(project, &[selection]).unwrap();
        collector.update(project).unwrap();
        let trace = store
            .observation(project, &original.id)
            .unwrap()
            .unwrap()
            .trace_id;
        assert_ne!(trace, previous.id);
        let results = comparisons();
        let result = &results["data"][0]["experiments"][0];
        assert_eq!(result["traceId"], trace);
        assert_eq!(result["observationId"], original.id);
        if starts_with_tool {
            assert_eq!(
                store.trace(project, &trace).unwrap().unwrap().output,
                "later reply"
            );
        }
        let io = request(&store, project, &input, "experiments.batchIO").unwrap();
        let expected_output = if starts_with_tool {
            "recorded reply"
        } else {
            "recorded result"
        };
        assert_eq!(io[0]["outputs"][0]["output"], expected_output);
        assert_eq!(io[0]["outputs"][0]["observationId"], original.id);

        // Simulate an older backfill that moved the observation while leaving the result behind.
        if live_kind == "GENERIC" {
            let later = step(
                13,
                "PLANNER_RESPONSE",
                &iso(live_time + 1_000_000_000),
                "reply added after backfill",
            );
            fs::write(&transcript, format!("{history}{later}\n")).unwrap();
            collector.update(project).unwrap();
            let mut tool = store.observation(project, &original.id).unwrap().unwrap();
            tool.end_ns = tool.start_ns + 2_000_000_000;
            store
                .ingest(
                    project,
                    &[Record {
                        trace: store.trace(project, &trace).unwrap().unwrap(),
                        observation: Some(tool),
                        root: false,
                    }],
                )
                .unwrap();
        }
        store
            .ingest(
                project,
                &[Record {
                    trace: previous,
                    observation: None,
                    root: true,
                }],
            )
            .unwrap();
        let mut stale = fixture;
        stale["observationId"] = Value::Null;
        store
            .put_resource(project, "experiment-items", stale)
            .unwrap();
        let legacy = rusqlite::Connection::open(&db).unwrap();
        legacy
            .execute(
                "UPDATE agent_cursors SET data=json_set(data,'$.transcript_version',1)",
                [],
            )
            .unwrap();
        collector.update(project).unwrap();
        let repaired = comparisons();
        let result = &repaired["data"][0]["experiments"][0];
        assert_eq!(result["traceId"], trace);
        assert_eq!(result["observationId"], original.id);
        assert_eq!(
            result["observationScores"]["quality-API-NUMERIC"]["average"],
            0.75
        );
        if live_kind == "GENERIC" {
            assert_eq!(result["startTime"], iso(original.start_ns));
            assert_eq!(result["latencyMs"], 2000.0);
        }
    }
}
