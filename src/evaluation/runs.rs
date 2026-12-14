use super::{
    INTERNAL_SOURCE,
    catalog::{self, get},
    judge, registry,
    rules::Job,
    worker,
};
use crate::{
    model::{iso, now_ns, parse_time, stable_id},
    observability::projections,
    resources::{read_resource, string_list},
    shared::{fail, required},
    store::Store,
};
use anyhow::{Context, Result, bail};
use rusqlite::Transaction;
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

const RUNS: &str = "evaluation-runs";

fn sync_execution_error(tx: &Transaction<'_>, project: &str, result: &Value) -> Result<()> {
    if result["success"] == false
        && let Some(trace) = result["executionTraceId"].as_str()
        && let Some(reason) = result["error"].as_str()
    {
        crate::providers::reject_completion(tx, project, trace, reason)?;
    }
    Ok(())
}

pub(crate) async fn test(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let start = Instant::now();
    let definition = registry::normalize(store, project, &input["definition"])?;
    let trace = required(input, "traceId")?;
    let id = required(input, "observationId")?;
    let observation = projections::observation(store, project, trace, id)?
        .ok_or_else(|| fail("NOT_FOUND", "Observation not found"))?;
    let trace = store.trace(project, trace)?.context("Trace not found")?;
    let experiment = store.experiment_context(project, &observation)?;
    let data = worker::evaluation_sample(&observation, &trace, project, &experiment);
    let mut result = registry::evaluate(
        store,
        project,
        input["evaluatorId"].as_str(),
        &definition,
        &data,
        &definition["variableMapping"],
        None,
    )
    .await
    .unwrap_or_else(|error| json!({"success":false,"error":error.to_string(),"variables":[]}));
    result["durationMs"] = json!(start.elapsed().as_millis() as u64);
    result["targetTraceId"] = json!(trace.id);
    let evaluator = input["evaluatorId"].as_str();
    let saved = evaluator.and_then(|id| get(store, project, id).ok());
    if let Some(owner) = &saved
        && owner["definition"] == definition
    {
        result["evaluatorVersionId"] = owner["latestVersion"]["id"].clone();
    }
    store.transaction(|tx| {
        if result["success"] == true
            && let Err(error) = registry::ensure_target(tx, project, &data)
                .and_then(|_| registry::check_result(tx, project, &definition, &result))
        {
            result = json!({
                "success":false, "error":error.to_string(), "durationMs":result["durationMs"],
                "variables":[], "executionTraceId":result["executionTraceId"],
                "estimatedCostUsd":result["estimatedCostUsd"],
                "evaluatorVersionId":result["evaluatorVersionId"], "targetTraceId":trace.id
            });
        }
        sync_execution_error(tx, project, &result)?;
        if let (Some(evaluator), Some(execution)) = (evaluator, result["executionTraceId"].as_str())
            && (Uuid::parse_str(evaluator).is_ok() || saved.is_some())
        {
            let run = Run {
                evaluator,
                rule: "test",
                target: execution,
                definition: &definition,
            };
            Store::write_resource(tx, project, RUNS, run.record(&result))?;
        }
        Ok(())
    })?;
    if let Some(fields) = result.as_object_mut() {
        fields.remove("_judgeDigest");
        fields.remove("_pluginEpoch");
        fields.remove("_grantGeneration");
        fields.remove("targetTraceId");
        fields.remove("evaluatorVersionId");
    }
    Ok(result)
}

struct Run<'a> {
    evaluator: &'a str,
    rule: &'a str,
    target: &'a str,
    definition: &'a Value,
}

// A preview can run before a version exists. Hash the normalized definition
// shared by preview and save, excluding version IDs and audit fields.
fn plugin_definition_digest(definition: &Value) -> String {
    let mut canonical = definition.clone();
    canonical.sort_all_objects();
    stable_id(&["plugin-definition-v1", &canonical.to_string()], 32)
}

impl Run<'_> {
    fn id(&self) -> String {
        stable_id(&[self.rule, self.evaluator, self.target], 16)
    }

    fn record(&self, result: &Value) -> Value {
        let mut row = json!({"id":self.id(),"evaluatorId":self.evaluator,
            "ruleId":self.rule,"targetId":self.target,"success":result["success"],"error":result["error"],
            "executionTraceId":result["executionTraceId"],"estimatedCostUsd":result["estimatedCostUsd"],
            "targetTraceId":result["targetTraceId"],"evaluatorVersionId":result["evaluatorVersionId"]});
        if self.definition["type"] == "PLUGIN" {
            row["plugin"] = self.definition["plugin"].clone();
            row["model"] = self.definition["model"].clone();
            if let Some(generation) = result["_grantGeneration"].as_str() {
                row["grantGeneration"] = json!(generation);
                if self.rule == "test" && result["success"] == true {
                    row["definitionDigest"] = json!(plugin_definition_digest(self.definition));
                }
            }
        } else if self.definition["type"] == "LLM_AS_JUDGE"
            && self.rule == "test"
            && result["success"] == true
        {
            row["definitionDigest"] = result["_judgeDigest"].clone();
        }
        row
    }

    // A crash after sending a paid request leaves a reservation. Replaying this
    // cursor must not send it again. A fresh backfill is an explicit retry.
    fn claim(
        &self,
        tx: &Transaction<'_>,
        project: &str,
        trace: &str,
        version: &Value,
    ) -> Result<bool> {
        if read_resource(tx, project, RUNS, &self.id())?.is_some() {
            return Ok(false);
        }
        if registry::uses_model(self.definition) {
            let mut pending =
                self.record(&json!({"targetTraceId":trace,"evaluatorVersionId":version}));
            pending["status"] = json!("RUNNING");
            Store::write_resource(tx, project, RUNS, pending)?;
        }
        Ok(true)
    }

    fn persist(
        &self,
        tx: &Transaction<'_>,
        project: &str,
        evaluator: &Value,
        sample: &Value,
        result: &Value,
        job: Job<'_>,
    ) -> Result<()> {
        let mut row = self.record(result);
        if row["success"] == true
            && let Err(error) = job
                .ensure_current(tx, project)
                .and_then(|_| registry::ensure_target(tx, project, sample))
                .and_then(|_| registry::check_result(tx, project, self.definition, result))
        {
            row["success"] = json!(false);
            row["error"] = json!(error.to_string());
        }
        if row["success"] == true {
            for (index, mut score) in evaluation_scores(evaluator, result).into_iter().enumerate() {
                let mut metadata = score["metadata"].as_object().cloned().unwrap_or_default();
                metadata.insert("evaluatorId".into(), json!(self.evaluator));
                metadata.insert("evaluationRuleId".into(), json!(self.rule));
                metadata.insert(
                    "executionTraceId".into(),
                    result["executionTraceId"].clone(),
                );
                metadata.insert(
                    "evaluatorVersionId".into(),
                    result["evaluatorVersionId"].clone(),
                );
                // Retain both pre-plugin stable ID formats for existing projects.
                let label = match self.definition["type"].as_str() {
                    Some("PLUGIN") => {
                        metadata.insert("plugin".into(), self.definition["plugin"].clone());
                        index.to_string()
                    }
                    Some("CODE") => format!("{}:{}", score["name"], score["value"]),
                    _ => score["value"].to_string(),
                };
                score["id"] = json!(stable_id(
                    &[self.rule, self.evaluator, self.target, &label],
                    16
                ));
                score["traceId"] = sample["traceId"].clone();
                score["observationId"] = sample["id"].clone();
                score["source"] = json!("EVAL");
                score["evaluatorId"] = json!(self.evaluator);
                score["metadata"] = json!(metadata);
                if let Some(config) = score["configId"].as_str()
                    && read_resource(tx, project, "score-configs", config)?
                        .is_none_or(|row| row["id"] != config)
                {
                    score["configId"] = Value::Null;
                }
                Store::put_score_on(tx, project, score)?;
            }
        }
        // Includes the second commit after a score write rolled the first one back.
        sync_execution_error(tx, project, &row)?;
        row["status"] = json!(if row["success"] == true {
            "COMPLETED"
        } else {
            "FAILED"
        });
        Store::write_resource(tx, project, RUNS, row)?;
        Ok(())
    }
}

// Called once on worker start before acquiring any new claims.
pub(super) fn recover_interrupted(store: &Store) -> Result<()> {
    store.access(|conn| {
        conn.execute("UPDATE resources SET data=json_set(data,'$.status','INTERRUPTED',
            '$.success',json('false'),'$.error','Model evaluation interrupted. Start a new backfill to retry.')
            WHERE kind='evaluation-runs' AND json_extract(data,'$.status')='RUNNING'",[])?;
        Ok(())
    })
}

pub(super) async fn evaluate_target(
    store: &Store,
    project: &str,
    job: Job<'_>,
    assignment: &Value,
    sample: &Value,
    target: &str,
) -> Result<()> {
    let rule = required(job.row(), "id")?;
    let id = required(assignment, "evaluatorId")?;
    let trace = required(sample, "traceId")?;
    let claimed = store.transaction(|tx| {
        job.ensure_current(tx, project)?;
        let Some(evaluator) = catalog::for_assignment(tx, project, assignment)? else {
            let run = Run {
                evaluator: id,
                rule,
                target,
                definition: &Value::Null,
            };
            let version = &assignment["evaluatorVersionId"];
            if run.claim(tx, project, trace, version)? {
                let mut row = run.record(&json!({"success":false,
                    "error":"Evaluator version no longer available",
                    "targetTraceId":trace, "evaluatorVersionId":version}));
                row["status"] = json!("FAILED");
                Store::write_resource(tx, project, RUNS, row)?;
            }
            return Ok(None);
        };
        let run = Run {
            evaluator: id,
            rule,
            target,
            definition: &evaluator["definition"],
        };
        let version = &evaluator["latestVersion"]["id"];
        Ok(run.claim(tx, project, trace, version)?.then_some(evaluator))
    })?;
    let Some(evaluator) = claimed else {
        return Ok(());
    };
    let definition = &evaluator["definition"];
    let run = Run {
        evaluator: id,
        rule,
        target,
        definition,
    };
    let version = &evaluator["latestVersion"]["id"];
    let mapping = if assignment["variableMapping"].is_null() {
        &definition["variableMapping"]
    } else {
        &assignment["variableMapping"]
    };
    let mut result = registry::evaluate(
        store,
        project,
        Some(id),
        definition,
        sample,
        mapping,
        Some(job),
    )
    .await
    .unwrap_or_else(|error| json!({"success":false,"error":error.to_string()}));
    result["targetTraceId"] = json!(trace);
    result["evaluatorVersionId"] = version.clone();
    let commit = |result: &Value| {
        store.transaction(|tx| run.persist(tx, project, &evaluator, sample, result, job))
    };
    if let Err(error) = commit(&result) {
        // An invalid score or a transient write error must never leave only a
        // subset of scores. Record the failure separately after rollback.
        result["success"] = json!(false);
        result["error"] = json!(error.to_string());
        commit(&result)?;
    }
    Ok(())
}

fn evaluation_scores(evaluator: &Value, result: &Value) -> Vec<Value> {
    if let Some(scores) = result["scores"].as_array() {
        return scores.clone();
    }
    let score = &result["result"]["score"];
    let values = score
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(score));
    values.iter().map(|value| {
        json!({"name":evaluator["name"],"dataType":evaluator["definition"]["outputDefinition"]["dataType"],
            "value":value,"comment":result["result"]["reasoning"]})
    }).collect()
}

pub(crate) fn costs(store: &Store, project: &str, input: &Value, field: &str) -> Result<Value> {
    let ids = string_list(input);
    if ids.len() > 100 {
        bail!("Choose up to 100 resources");
    }
    let cutoff = now_ns() - 7 * 86_400_000_000_000;
    let runs = store.resources(project, RUNS)?;
    Ok(json!(
        ids.into_iter()
            .filter_map(|id| {
                let total = runs
                    .iter()
                    .filter(|run| {
                        run[field] == id
                            && parse_time(&run["createdAt"]).is_some_and(|at| at >= cutoff)
                    })
                    .filter_map(|run| run["estimatedCostUsd"].as_f64())
                    .reduce(|a, b| a + b);
                total.map(|cost| (id, json!(cost)))
            })
            .collect::<serde_json::Map<_, _>>()
    ))
}

pub(crate) fn activation_estimates(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let ids = string_list(&input["evaluatorIds"]);
    if ids.is_empty() || ids.len() > 100 {
        bail!("Choose up to 100 evaluators");
    }
    let sampling = input["sampling"]
        .as_f64()
        .filter(|rate| (0.0..=1.0).contains(rate))
        .context("Invalid evaluation sampling rate")?;
    let range = &input["timeRange"];
    let from = parse_time(&range["from"]).unwrap_or_else(|| now_ns() - 7 * 86_400_000_000_000);
    let to = parse_time(&range["to"]).unwrap_or_else(now_ns);
    if from > to {
        bail!("Invalid evaluation date range");
    }
    let mut filters = input["filter"].as_array().cloned().unwrap_or_default();
    filters.extend([
        json!({"column":"startTime","type":"datetime","operator":">=","value":iso(from)}),
        json!({"column":"startTime","type":"datetime","operator":"<=","value":iso(to)}),
        json!({"column":"source","type":"stringOptions","operator":"none of","value":[INTERNAL_SOURCE]}),
    ]);
    let matching = projections::event_rows(store, project, &json!({"filter":filters}))?.len();
    let runs = store.resources(project, RUNS)?;
    let mut results = Vec::with_capacity(ids.len());
    for id in &ids {
        let evaluator = get(store, project, id)?;
        let definition = &evaluator["definition"];
        let test_cost = if !registry::uses_model(definition) {
            Some(0.0)
        } else if definition["type"] == "PLUGIN" {
            let digest = plugin_definition_digest(definition);
            // Reauthorization can change pricing even for the same model.
            store
                .access(|db| crate::plugins::grant_generation(db, project, definition))
                .ok()
                .flatten()
                .and_then(|generation| {
                    runs.iter()
                        .filter(|run| {
                            run["evaluatorId"] == *id
                                && run["ruleId"] == "test"
                                && run["success"] == true
                                && run["grantGeneration"] == generation
                                && run["plugin"] == definition["plugin"]
                                && run["model"] == definition["model"]
                                && run["definitionDigest"] == digest
                        })
                        .find_map(|run| run["estimatedCostUsd"].as_f64())
                })
        } else {
            // A draft ID survives type changes. A client-supplied price alone
            // cannot identify the model and prompt that produced it.
            judge::current_quote_digest(store, project, definition)
                .ok()
                .and_then(|digest| {
                    runs.iter()
                        .filter(|run| {
                            run["evaluatorId"] == *id
                                && run["ruleId"] == "test"
                                && run["success"] == true
                                && run["definitionDigest"] == digest
                        })
                        .find_map(|run| run["estimatedCostUsd"].as_f64())
                })
        };
        results.push(json!({"evaluatorId":id,"matchingObservations":matching,"sampling":sampling,
            "testRunCostUsd":test_cost,"estimatedCostUsd":test_cost.map(|cost|cost * matching as f64 * sampling)}));
    }
    Ok(json!(results))
}

pub(crate) fn summaries(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let ids = string_list(input);
    if ids.is_empty() || ids.len() > 100 {
        bail!("Choose up to 100 evaluators");
    }
    let runs = store.resources(project, RUNS)?;
    Ok(json!(
        ids.into_iter()
            .map(|id| {
                let rows = runs.iter().filter(|run| run["evaluatorId"] == id);
                let (total, failed) = rows.fold((0, 0), |(total, failed), run| {
                    (total + 1, failed + usize::from(run["success"] == false))
                });
                (id, json!({"total":total,"failed":failed}))
            })
            .collect::<serde_json::Map<_, _>>()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Observation, Record, Trace},
        store::DEFAULT_PROJECT,
    };

    fn put_target(store: &Store, project: &str, trace: &str, span: &str) -> Result<()> {
        store.ingest(
            project,
            &[Record {
                trace: Trace {
                    id: trace.into(),
                    ..Default::default()
                },
                observation: Some(Observation {
                    id: span.into(),
                    trace_id: trace.into(),
                    input: json!("in"),
                    output: json!("out"),
                    ..Default::default()
                }),
                root: true,
            }],
        )
    }

    fn target_sample(store: &Store, project: &str) -> Result<Value> {
        let trace = store.trace(project, "t")?.unwrap();
        let observation = projections::observation(store, project, "t", "s")?.unwrap();
        Ok(worker::evaluation_sample(
            &observation,
            &trace,
            project,
            &store.experiment_context(project, &observation)?,
        ))
    }

    fn put_reference(store: &Store, project: &str, expected: &str) -> Result<()> {
        store.put_resource(
            project,
            "experiments",
            json!({"id":"exp","status":"Complete"}),
        )?;
        store.put_resource(project, "experiment-items", json!({"id":"row","traceId":"t",
            "experimentId":"exp","datasetItemId":"item","expectedOutput":expected,"datasetItemMetadata":{}}))?;
        Ok(())
    }

    #[test]
    fn changing_the_reference_invalidates_a_pending_sample() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        put_target(&store, project, "t", "s")?;
        put_reference(&store, project, "out")?;
        let sample = target_sample(&store, project)?;
        store.access(|db| registry::ensure_target(db, project, &sample))?;
        put_reference(&store, project, "new answer")?;
        let error = store
            .access(|db| registry::ensure_target(db, project, &sample))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Evaluation target changed while evaluating"
        );
        Ok(())
    }

    #[test]
    fn backfill_discards_scores_when_only_the_original_observation_is_deleted() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let other = store.create_project("Other")?;
        put_target(&store, project, "t", "s")?;
        put_target(&store, project, "t", "sibling")?;
        put_target(&store, project, "other", "s")?;
        put_target(&store, &other.id, "t", "s")?;
        let sample = target_sample(&store, project)?;
        let run = Run {
            evaluator: "code",
            rule: "batch",
            target: "target",
            definition: &json!({"type":"CODE"}),
        };
        store.transaction(|tx| {
            registry::ensure_target(tx, project, &sample)?;
            tx.execute(
                "DELETE FROM observations WHERE project=?1 AND trace='t' AND id='s'",
                [project],
            )?;
            run.persist(
                tx,
                project,
                &json!({}),
                &sample,
                &json!({"success":true,"scores":[{"name":"Quality","value":1}]}),
                Job::Backfill(&json!({"id":"batch"})),
            )
        })?;
        let saved = store.resource(project, RUNS, &run.id())?.unwrap();
        assert_eq!(saved["status"], "FAILED");
        assert_eq!(saved["success"], false);
        assert_eq!(
            saved["error"],
            "Evaluation target trace or observation no longer exists"
        );
        assert_eq!(store.scores(project, None, None, 10, 0)?.1, 0);
        Ok(())
    }

    #[test]
    fn interrupted_paid_request_is_never_resent_for_the_same_target() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let other = store.create_project("Other")?;
        let definition = json!({"type":"PLUGIN","usesModel":true,"plugin":{"id":"example.judge"}});
        let run = Run {
            evaluator: "id",
            rule: "job",
            target: "trace-span",
            definition: &definition,
        };
        let claim = |project: &str| {
            store.transaction(|tx| run.claim(tx, project, "trace", &json!("version-1")))
        };
        assert!(claim(project)?);
        assert!(!claim(project)?);
        recover_interrupted(&store)?;
        let record = store.resource(project, RUNS, &run.id())?.unwrap();
        assert_eq!(record["success"], false);
        assert_eq!(record["status"], "INTERRUPTED");
        assert_eq!(record["evaluatorVersionId"], "version-1");
        assert_eq!(record["plugin"]["id"], "example.judge");
        assert!(!claim(project)?);
        assert!(claim(&other.id)?);
        Ok(())
    }

    #[tokio::test]
    async fn code_scores_and_run_commit_together_and_survive_replay() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        let source = r#"function evaluate(ctx) {return {scores:[
            {name:"Exact",value:ctx.observation.output===ctx.experiment.itemExpectedOutput,dataType:"BOOLEAN"},
            {name:"Label",value:"pass",metadata:{evaluatorId:"untrusted"},configId:"unknown"}
        ]}}"#;
        let id = catalog::save(
            &store,
            project,
            &json!({"name":"Quality","definition":{"type":"CODE",
            "sourceCodeLanguage":"TYPESCRIPT","sourceCode":source,"sourceJavaScript":source}}),
            false,
        )?;
        put_target(&store, project, "t", "s")?;
        put_reference(&store, project, "out")?;
        let sample = target_sample(&store, project)?;
        let assignment = json!({"evaluatorId":id});
        store.access(|conn| {
            Ok(conn.execute_batch(
                "CREATE TEMP TRIGGER reject_label BEFORE INSERT ON scores WHEN NEW.name='Label'
             BEGIN SELECT RAISE(ABORT,'rejected'); END;",
            )?)
        })?;
        evaluate_target(
            &store,
            project,
            Job::Backfill(&json!({"id":"broken"})),
            &assignment,
            &sample,
            "target",
        )
        .await?;
        let failed = store.resources(project, RUNS)?;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0]["success"], false);
        let execution = required(&failed[0], "executionTraceId")?;
        let (observations, _) = store.observations(project, Some(execution), None, 10, 0)?;
        assert_eq!(observations[0].level, "ERROR");
        assert_eq!(
            observations[0].status_message.as_deref(),
            failed[0]["error"].as_str()
        );
        assert_eq!(store.scores(project, Some("t"), None, 10, 0)?.1, 0);
        store.access(|conn| Ok(conn.execute_batch("DROP TRIGGER reject_label")?))?;
        for _ in 0..2 {
            evaluate_target(
                &store,
                project,
                Job::Backfill(&json!({"id":"successful"})),
                &assignment,
                &sample,
                "target",
            )
            .await?;
        }
        let (scores, count) = store.scores(project, Some("t"), None, 10, 0)?;
        assert_eq!(count, 2);
        assert!(
            scores.iter().all(
                |score| score["observationId"] == "s" && score["metadata"]["evaluatorId"] == id
            )
        );
        assert!(
            scores
                .iter()
                .any(|score| score["name"] == "Exact" && score["value"] == 1)
        );
        assert!(scores.iter().any(|score| score["name"] == "Label"
            && score["stringValue"] == "pass"
            && score["configId"].is_null()));
        let records = store.resources(project, RUNS)?;
        assert_eq!(records.len(), 2);
        assert_eq!(
            records
                .iter()
                .filter(|record| record["success"] == true)
                .count(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn incompatible_or_missing_providers_never_fall_back_to_judge() -> Result<()> {
        let store = Store::memory()?;
        let project = DEFAULT_PROJECT;
        for definition in [
            json!({"type":"UNREGISTERED"}),
            json!({"type":"CODE","plugin":{"id":"unknown"}}),
            json!({"type":"PLUGIN","plugin":{"id":"missing"},"config":{}}),
        ] {
            assert!(
                catalog::save(
                    &store,
                    project,
                    &json!({"name":"Missing","definition":definition}),
                    false
                )
                .is_err()
            );
        }
        assert!(store.resources(project, "evaluators")?.is_empty());
        let error = registry::evaluate(
            &store,
            project,
            None,
            &json!({"type":"UNKNOWN"}),
            &Value::Null,
            &Value::Null,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "Unknown evaluator type");
        Ok(())
    }
}
