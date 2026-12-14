//! Lifecycle of the optional legacy score attached to a generated item.
use crate::{
    evaluation::legacy::Claim,
    resources::read_resource,
    shared::required,
    store::{Store, decode},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

// A saved output is final for generation. Only a pending evaluation can
// have been interrupted, and its reservation must survive the restart.
pub(super) fn recover_evaluation(
    tx: &Transaction<'_>,
    project: &str,
    saved: &Value,
    reference: &str,
) -> Result<()> {
    let Some(trace) = saved["traceId"].as_str() else {
        return Ok(());
    };
    let evaluator = match saved["evaluationStatus"].as_str() {
        Some("Running") => required(saved, "evaluatorId")?.to_owned(),
        None if saved["score"].is_null() && saved["status"] != "Failed" => {
            let Some(id) = Claim::pending_evaluator(tx, project, trace, reference)? else {
                return Ok(());
            };
            id
        }
        _ => return Ok(()),
    };
    let (status, error) = match saved["evaluationError"].as_str() {
        Some(error) => ("Failed", error),
        None => (
            "Interrupted",
            "Evaluation interrupted. The provider may have charged for this request. Retry manually with workspace.evaluate.",
        ),
    };
    Store::write_resource(
        tx,
        project,
        "experiment-items",
        json!({
            "id":saved["id"], "status":"Partial", "evaluatorId":evaluator,
            "evaluationStatus":status, "evaluationError":error
        }),
    )?;
    Ok(())
}

pub(crate) fn evaluation_item(
    db: &Connection,
    project: &str,
    trace: &str,
    evaluator: &str,
) -> Result<Option<Value>> {
    let row: Option<String> = db
        .query_row(
            "SELECT data FROM resources WHERE project=?1 AND kind='experiment-items'
             AND json_extract(data,'$.traceId')=?2
             AND (data->>'$.evaluatorId'=?3 OR (data->>'$.evaluatorId' IS NULL
                  AND data->>'$.evaluatorReference' IS NOT NULL))
             AND data->>'$.evaluationStatus' IS NOT NULL",
            params![project, trace, evaluator],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = row else { return Ok(None) };
    let item: Value = decode(&raw)?;
    // Only unresolved references may match by name. Once resolved, keep
    // the canonical ID even if that name is later assigned to another judge.
    if item["evaluatorId"].is_null() {
        let reference = required(&item, "evaluatorReference")?;
        if !read_resource(db, project, "evaluators", reference)?
            .is_some_and(|judge| judge["id"] == evaluator)
        {
            return Ok(None);
        }
    }
    Ok(Some(item))
}

pub(crate) fn record_manual_score(
    tx: &Transaction<'_>,
    project: &str,
    current: &Value,
    evaluator: &str,
    score: &Value,
) -> Result<()> {
    let id = required(current, "id")?;
    Store::write_resource(
        tx,
        project,
        "experiment-items",
        json!({
            "id":id, "status":"Complete", "score":score, "evaluatorId":evaluator,
            "evaluationStatus":"Complete", "evaluationError":null
        }),
    )?;
    // An active experiment will count its own results when it finishes.
    let run = required(current, "experimentId")?;
    if current["evaluationError"].is_string()
        && let Some(job) = read_resource(tx, project, "experiments", run)?
        && job["status"] == "Partial"
    {
        finish_run(
            tx,
            project,
            &job,
            job["completed"].as_u64().unwrap_or_default(),
            job["failed"].as_u64().unwrap_or_default(),
            job["finishedAt"].clone(),
        )?;
    }
    Ok(())
}

pub(super) fn finish_run(
    tx: &Transaction<'_>,
    project: &str,
    job: &Value,
    complete: u64,
    failures: u64,
    finished_at: Value,
) -> Result<i64> {
    let id = required(job, "id")?;
    // Count stored errors in the same transaction as the summary. A manual
    // retry can resolve one while another item is still being generated.
    let evaluation_failures: i64 = if job["evaluator"].is_string() {
        tx.query_row(
            "SELECT COUNT(*) FROM resources WHERE project=?1 AND kind='experiment-items'
             AND data->>'$.experimentId'=?2 AND data->>'$.evaluationError' IS NOT NULL",
            params![project, id],
            |row| row.get(0),
        )?
    } else {
        0
    };
    let status = if failures == 0 && evaluation_failures == 0 {
        "Complete"
    } else if complete == 0 {
        "Failed"
    } else {
        "Partial"
    };
    Store::write_resource(
        tx,
        project,
        "experiments",
        json!({
            "id":id,"status":status,"finishedAt":finished_at,
            "completed":complete,"failed":failures,"evaluationFailed":evaluation_failures
        }),
    )?;
    Ok(evaluation_failures)
}
