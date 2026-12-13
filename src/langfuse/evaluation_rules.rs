use crate::{
    evaluation::{rules, runs},
    shared::{fail, required},
    store::Store,
};
use anyhow::Result;
use serde_json::Value;

pub(super) use rules::{MAX_BACKFILL_ITEMS, queue_batch};

pub(super) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let operation = name.trim_start_matches("evalsV2.rules.");
    match operation {
        "list"
        | "filterOptions"
        | "reusableFilters"
        | "listForExperimentDataset"
        | "listRulesForEvaluator" => rules::browse(store, project, operation, input),
        "get" => rules::details(store, project, required(input, "ruleId")?),
        "suggestName" => Ok(Value::Null),
        "costByRuleIds" => runs::costs(store, project, &input["ruleIds"], "ruleId"),
        "create"
        | "createOrAttachFromEvaluatorFilters"
        | "update"
        | "setEnabled"
        | "attach"
        | "detach" => rules::change(store, project, operation, input),
        "delete" | "deleteMany" | "setManyEnabled" => rules::bulk(store, project, operation, input),
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}
