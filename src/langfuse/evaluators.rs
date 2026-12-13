use crate::{
    evaluation::{catalog, judge, runs},
    shared::{fail, required},
    store::Store,
};
use anyhow::Result;
use serde_json::Value;

pub(super) async fn request(
    store: &Store,
    project: &str,
    name: &str,
    input: &Value,
) -> Result<Value> {
    match name {
        "evalsV2.list" => catalog::browse(store, project, catalog::View::Table, input),
        "evalsV2.listGallery" => catalog::browse(store, project, catalog::View::Gallery, input),
        "evalsV2.filterOptions" => catalog::browse(store, project, catalog::View::Filters, input),
        "evalsV2.options" => catalog::browse(store, project, catalog::View::Options, input),
        "evalsV2.get" => catalog::details(store, project, required(input, "evaluatorId")?),
        "evalsV2.versions" => catalog::versions(store, project, input),
        "evalsV2.create" | "evalsV2.update" => {
            let id = catalog::save(store, project, input, name == "evalsV2.update")?;
            catalog::details(store, project, &id)
        }
        "evalsV2.delete" | "evalsV2.deleteMany" => catalog::delete(store, project, input),
        "evalsV2.test" => runs::test(store, project, input).await,
        "evalsV2.activationCostEstimates" => runs::activation_estimates(store, project, input),
        "evalsV2.executionSummaries" => runs::summaries(store, project, &input["evaluatorIds"]),
        "evalsV2.costByEvaluatorIds" => {
            runs::costs(store, project, &input["evaluatorIds"], "evaluatorId")
        }
        "evalsV2.suggestName" | "evalsV2.suggestDescription" => {
            judge::suggest(store, project, input, name == "evalsV2.suggestName").await
        }
        "defaultLlmModel.fetchDefaultModel" => judge::fetch_default(store, project),
        "defaultLlmModel.upsertDefaultModel" => judge::set_default(store, project, input).await,
        "defaultLlmModel.deleteDefaultModel" => judge::delete_default(store, project),
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}
