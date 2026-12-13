use super::{INTERNAL_SOURCE, legacy::evaluate_trace};
use crate::{
    model::{now_ns, parse_time, stable_id},
    resources::read_resource,
    shared::required,
    store::Store,
};
use anyhow::Result;
use rusqlite::params;
use serde_json::json;

const RULES: &str = "evaluation-rules";
const PAGE: usize = 50;

pub(crate) async fn poll_evaluators(store: &Store, project: &str) -> Result<()> {
    poll_until(store, project, now_ns() - 5_000_000_000).await
}

pub(super) async fn poll_until(store: &Store, project: &str, until: i64) -> Result<()> {
    for rule in store
        .resources(project, RULES)?
        .into_iter()
        .filter(|row| row["evaluator"].is_string() && row["active"] != false)
    {
        let since = rule["cursorNs"]
            .as_i64()
            .or_else(|| parse_time(&rule["createdAt"]))
            .unwrap_or(until);
        if since >= until {
            continue;
        }
        // A long experiment can finish after we have polled past its start.
        // Use receipt time, falling back to start time for pre-receipt rows.
        // Existing timestamp-only cursors include the entire boundary tick.
        let after = rule["cursorTraceId"].as_str();
        // An old ID tie-breaker orders only traces that *started* at the
        // boundary. A later arrival with an earlier start may have a lower ID.
        let old_order = rule["cursorClock"] != "received";
        let source = rule["source"].as_str().filter(|s| !s.is_empty());
        let rows = store.access(|db| {
            let mut query = db.prepare(
                "WITH eligible AS (
                   SELECT id,start_ns,COALESCE(NULLIF(received_ns,0),start_ns) AS arrived
                   FROM traces WHERE project=?1 AND source<>?2 AND (?3 IS NULL OR source=?3)
                 )
                 SELECT id,arrived FROM eligible WHERE arrived>=?4 AND arrived<?5
                 AND (?6 IS NULL OR arrived>?4 OR id>?6 OR (?7 AND start_ns<>?4))
                 ORDER BY arrived,id LIMIT ?8",
            )?;
            Ok(query
                .query_map(
                    params![
                        project,
                        INTERNAL_SOURCE,
                        source,
                        since,
                        until,
                        after,
                        old_order,
                        i64::try_from(PAGE)?
                    ],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let reference = rule["evaluator"].as_str().unwrap_or_default();
        let evaluator = store.resource(project, "evaluators", reference)?;
        // A legacy rule may refer to the evaluator by name. Scores always use its ID.
        let evaluator_id = evaluator
            .as_ref()
            .and_then(|row| row["id"].as_str())
            .unwrap_or(reference);
        let id = required(&rule, "id")?;
        for (trace, _) in &rows {
            let score = stable_id(&["evaluator", trace, evaluator_id], 16);
            if store.score(project, &score)?.is_some() {
                continue;
            }
            // A single page may make multiple paid requests. Stop after a pause or edit.
            if store.resource(project, RULES, id)?.as_ref() != Some(&rule) {
                break;
            }
            if let Err(error) = evaluate_trace(
                store,
                project,
                &json!({"traceId":trace,"evaluator":evaluator_id}),
            )
            .await
            {
                store.put_resource(
                    project, "evaluation-errors",
                    json!({"evaluationRuleId":rule["id"], "traceId":trace, "error":error.to_string()}),
                )?;
            }
        }
        let (cursor, last_id) = match rows.last() {
            Some((id, at)) if rows.len() == PAGE => (*at, Some(id)),
            _ => (until, None),
        };
        store.transaction(|tx| {
            // Do not recreate a deleted rule or overwrite an edit made during a model call.
            if read_resource(tx, project, RULES, id)?.as_ref() == Some(&rule) {
                Store::write_resource(
                    tx,
                    project,
                    RULES,
                    json!({
                        "id":id, "cursorNs":cursor, "cursorTraceId":last_id, "cursorClock":"received",
                    }),
                )?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Record, Trace},
        store::DEFAULT_PROJECT,
    };

    fn with_rule(rule: serde_json::Value) -> Result<Store> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        store.put_resource(
            project,
            "evaluators",
            json!({
                "name":"Legacy", "id":"eval", "type":"code", "code":"() => ({value:1})"
            }),
        )?;
        store.put_resource(project, RULES, rule)?;
        Ok(store)
    }

    fn experiment(id: &str, start_ns: i64, received_ns: i64) -> Record {
        Record {
            trace: Trace {
                id: id.into(),
                source: "Experiment".into(),
                start_ns,
                received_ns,
                ..Default::default()
            },
            observation: None,
            root: true,
        }
    }

    #[tokio::test]
    async fn experiment_finishing_after_an_empty_poll_is_evaluated_on_arrival() -> Result<()> {
        let project = DEFAULT_PROJECT;
        let store = with_rule(json!({
            "id":"rule", "evaluator":"eval", "source":"Experiment", "cursorNs":1,
        }))?;

        // The model started at 10. Polling advanced past that point before
        // the completion was stored at 30. No wall-clock delay is needed.
        poll_until(&store, project, 20).await?;
        assert_eq!(
            store.resource(project, RULES, "rule")?.unwrap()["cursorNs"],
            20
        );
        store.ingest(project, &[experiment("slow", 10, 30)])?;
        poll_until(&store, project, 30).await?;
        assert_eq!(store.scores(project, None, None, 0, 0)?.1, 0);
        poll_until(&store, project, 31).await?;
        let score = stable_id(&["evaluator", "slow", "eval"], 16);
        assert_eq!(store.score(project, &score)?.unwrap()["value"], 1);
        Ok(())
    }

    #[tokio::test]
    async fn old_start_cursor_does_not_skip_a_late_arrival_with_a_lower_id() -> Result<()> {
        let project = DEFAULT_PROJECT;
        let store = with_rule(json!({
            "id":"rule", "evaluator":"eval", "cursorNs":20, "cursorTraceId":"m",
        }))?;
        store.ingest(
            project,
            &[
                experiment("a-processed", 20, 0),
                experiment("b-late", 10, 20),
                experiment("z-historical", 20, 0),
            ],
        )?;
        poll_until(&store, project, 21).await?;
        assert_eq!(store.scores(project, None, None, 0, 0)?.1, 2);
        assert_eq!(store.scores(project, Some("a-processed"), None, 0, 0)?.1, 0);
        Ok(())
    }

    #[tokio::test]
    async fn pausing_a_legacy_rule_stops_the_page_without_advancing_its_cursor() -> Result<()> {
        let project = DEFAULT_PROJECT;
        let time = now_ns() - 60_000_000_000;
        let store = with_rule(json!({
            "id":"rule", "evaluator":"eval", "cursorNs":time, "source":"SDK"
        }))?;
        store.ingest(
            project,
            &[("first", "SDK"), ("second", "SDK"), ("excluded", "Agent")].map(|(id, source)| {
                Record {
                    trace: Trace {
                        id: id.into(),
                        source: source.into(),
                        start_ns: time,
                        ..Default::default()
                    },
                    observation: None,
                    root: true,
                }
            }),
        )?;
        store.access(|db| {
            db.execute_batch(
                "CREATE TEMP TRIGGER pause_rule AFTER INSERT ON scores BEGIN
                 UPDATE resources SET data=json_set(data,'$.active',json('false'))
                 WHERE project=NEW.project AND kind='evaluation-rules' AND id='rule';
                 END;",
            )?;
            Ok(())
        })?;
        poll_evaluators(&store, project).await?;
        let saved = store.resource(project, RULES, "rule")?.unwrap();
        assert_eq!(saved["active"], false);
        assert_eq!(saved["cursorNs"], time);
        let (scores, total) = store.scores(project, None, None, 10, 0)?;
        assert_eq!(total, 1);
        assert_eq!(scores[0]["traceId"], "first");
        Ok(())
    }

    #[tokio::test]
    async fn legacy_cursor_pages_tied_traces_without_internal_runs_or_duplicate_scores()
    -> Result<()> {
        let project = DEFAULT_PROJECT;
        let time = now_ns() - 60_000_000_000;
        let store = with_rule(json!({
            "id":"rule", "evaluator":"Legacy", "cursorNs":time,
        }))?;
        let record = |id: String, source: &str, received_ns| Record {
            trace: Trace {
                id,
                source: source.into(),
                start_ns: time - 1,
                received_ns,
                ..Default::default()
            },
            observation: None,
            root: true,
        };
        let traces = (0..=PAGE)
            .flat_map(|i| {
                [
                    record(format!("source-{i:03}"), "SDK", time),
                    record(format!("internal-{i:03}"), INTERNAL_SOURCE, time + 1),
                ]
            })
            .collect::<Vec<_>>();
        store.ingest(project, &traces)?;
        let other = store.create_project("Other")?;
        store.ingest(&other.id, &[record("other".into(), "SDK", time)])?;
        let existing = stable_id(&["evaluator", "source-000", "eval"], 16);
        store.put_score(
            project,
            json!({"id":existing,"name":"Legacy","traceId":"source-000","value":42}),
        )?;

        poll_until(&store, project, time + 2).await?;
        let cursor = store.resource(project, RULES, "rule")?.unwrap();
        assert_eq!(cursor["cursorNs"], time);
        assert_eq!(cursor["cursorTraceId"], "source-049");
        assert_eq!(store.scores(project, None, None, 0, 0)?.1, PAGE);
        assert_eq!(store.score(project, &existing)?.unwrap()["value"], 42);
        poll_until(&store, project, time + 2).await?;
        let cursor = store.resource(project, RULES, "rule")?.unwrap();
        assert!(cursor["cursorTraceId"].is_null());
        assert!(cursor["cursorNs"].as_i64().unwrap() > time);
        assert_eq!(store.scores(project, None, None, 0, 0)?.1, PAGE + 1);
        assert!(store.resources(project, "evaluation-errors")?.is_empty());
        Ok(())
    }
}
