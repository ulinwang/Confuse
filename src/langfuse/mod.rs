use crate::{
    desktop::required,
    model::{iso, now_ns, parse_time},
    store::Store,
};
use anyhow::{Result, anyhow, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::{fmt, sync::LazyLock};

mod annotation;
mod batch_actions;
pub(crate) mod batch_exports;
mod code_evaluator;
mod comments;
mod dashboard;
mod dataset_batch;
pub(crate) mod dataset_history;
pub(crate) mod dataset_media;
mod datasets;
pub(crate) mod evaluation_rules;
mod evaluators;
mod experiment_items;
pub(crate) mod gateway;
pub(crate) mod gateway_budgets;
pub(crate) mod gateway_connections;
mod legacy_evaluators;
pub(crate) mod model_pricing;
pub(crate) mod monitors;
pub(crate) mod playground;
mod projects;
mod prompt_metrics;
mod score_analytics;
mod scores;
mod session_views;
pub(crate) mod topic_maps;
pub(crate) mod topic_setup;
mod tracing;
mod users;
mod versioned;
mod views;

const LOCAL_ORGANIZATION: &str = "local";
static PROCEDURES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../desktop/next/procedures.json"))
        .expect("valid Langfuse procedure manifest")
});

#[derive(Debug)]
struct ProcedureError {
    code: &'static str,
    message: String,
}

impl fmt::Display for ProcedureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProcedureError {}

fn fail(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    ProcedureError {
        code,
        message: message.into(),
    }
    .into()
}

pub(crate) fn session(store: &Store) -> Result<Value> {
    let projects = store.access(|conn| {
        let mut statement = conn.prepare(
            "SELECT id,name,created_ns,EXISTS(SELECT 1 FROM traces WHERE project=projects.id)
             FROM projects ORDER BY created_ns,id",
        )?;
        Ok(statement
            .query_map([], |row| {
                Ok(json!({
                    "id": row.get::<_, String>(0)?,
                    "name": row.get::<_, String>(1)?,
                    "createdAt": iso(row.get(2)?),
                    "hasTraces": row.get::<_, bool>(3)?,
                    "metadata": {}, "deletedAt": null, "retentionDays": null,
                    "forceV3Experience": false, "traceEvalsEnabled": true, "scoreEditsDisabled": false,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let last_project = store.access(|conn| {
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "SELECT projects.id FROM projects JOIN settings ON settings.value=projects.id
             WHERE settings.key='last-visited-project'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
    })?;
    let display_name = store.access(|conn| {
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "SELECT value FROM settings WHERE key='account-display-name'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
    })?;
    Ok(json!({ "projects": projects, "lastProjectId": last_project, "displayName": display_name }))
}

pub(crate) async fn request(store: &Store, payload: &Value) -> Result<Value> {
    let name = required(payload, "procedure")?;
    let input = &payload["input"];
    let result = execute(store, name, input).await;
    Ok(match result {
        Ok(mut data) => {
            let mut dates = Vec::new();
            // Agent graph consumers take the wire timestamps as ISO strings.
            if !matches!(
                name,
                "events.getAgentGraphData"
                    | "traces.getAgentGraphData"
                    | "sessions.agentGraphDataForSessionFromEvents"
            ) {
                mark_dates(&data, "", &mut dates, name.starts_with("topics."));
            }
            if name == "models.lastUsedByModelIds"
                && let Some(rows) = data.as_object()
            {
                dates.extend(rows.keys().cloned());
            }
            if matches!(
                name,
                "datasets.listDatasetVersions" | "datasets.itemVersionHistory"
            ) && let Some(rows) = data.as_array()
            {
                dates.extend((0..rows.len()).map(|index| index.to_string()));
            }
            let bigints = if name == "prompts.versionMetrics" {
                (0..data.as_array().map_or(0, Vec::len))
                    .map(|index| format!("{index}.observationCount"))
                    .collect()
            } else {
                users::bigint_fields(name, &data)
            };
            let decimals = if matches!(name, "sessions.metrics" | "sessions.metricsFromEvents") {
                tracing::serialize_session_costs(&mut data)
            } else {
                Vec::new()
            };
            json!({ "bigints":bigints, "data": data, "dates": dates, "decimals": decimals })
        }
        Err(error) => {
            let code = error
                .downcast_ref::<ProcedureError>()
                .map(|details| details.code)
                .unwrap_or_else(|| {
                    if error.is::<rusqlite::Error>() {
                        "INTERNAL_SERVER_ERROR"
                    } else {
                        "BAD_REQUEST"
                    }
                });
            json!({ "error": { "code": code, "message": error.to_string() } })
        }
    })
}

async fn execute(store: &Store, name: &str, input: &Value) -> Result<Value> {
    if !input.is_object() {
        bail!("Expected an object");
    }
    let project = match PROCEDURES[name][1].as_str() {
        Some("project") => {
            let id = required(input, "projectId")?;
            let exists = store.access(|conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?)
            })?;
            if !exists {
                return Err(fail("NOT_FOUND", "Project not found"));
            }
            id
        }
        Some("organization") => {
            if input["orgId"] != LOCAL_ORGANIZATION && input["organizationId"] != LOCAL_ORGANIZATION
            {
                return Err(fail("FORBIDDEN", "Invalid local workspace"));
            }
            ""
        }
        Some("application") => "",
        _ => {
            return Err(fail(
                "NOT_IMPLEMENTED",
                format!("Workspace procedure is unavailable: {name}"),
            ));
        }
    };
    let value = match name {
        "public.traceReadConfig" => json!({ "v4WriteMode": "dual" }),
        "public.tracingSearchConfig" => json!({ "legacyTracingIoSearchEnabled": true }),
        "public.markdownRenderConfig" => json!({ "characterLimit": 200_000 }),
        "public.checkUpdate" => Value::Null,
        "userAccount.updateDisplayName" => {
            let name = required(input, "name")?.trim();
            if name.is_empty() || name.chars().count() > 100 || name.contains(['<', '>', '\0']) {
                return Err(fail("BAD_REQUEST", "Invalid display name"));
            }
            store.access(|conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO settings(key,value) VALUES('account-display-name',?1)",
                    [name],
                )?;
                Ok(Value::Null)
            })?
        }
        "backgroundMigrations.status" => json!({ "status": "FINISHED" }),
        "evals.codeEvalCapabilities" => {
            json!({ "enabled": true, "supportedSourceCodeLanguages": ["TYPESCRIPT"] })
        }
        "evals.globalJobConfigs" => json!(evaluation_rules::MAX_BACKFILL_ITEMS),
        _ if name.starts_with("evals.") => legacy_evaluators::request(store, project, name, input)?,
        "batchAction.runEvaluation.create" => evaluation_rules::queue_batch(store, project, input)?,
        "batchAction.addToDataset.create" => dataset_batch::queue(store, project, input)?,
        "batchAction.all" | "batchAction.byId" | "table.getIsBatchActionInProgress" => {
            batch_actions::request(store, project, name, input)?
        }
        _ if name.starts_with("batchExport.") => {
            batch_exports::request(store, project, name, input)?
        }
        _ if name.starts_with("evalsV2.rules.") => {
            evaluation_rules::request(store, project, name, input)?
        }
        _ if name.starts_with("evalsV2.") || name.starts_with("defaultLlmModel.") => {
            evaluators::request(store, project, name, input).await?
        }
        "webCallouts.enabled" => {
            json!({ "enabled": false, "id": null, "name": null, "toastMessage": null })
        }
        "media.getByTraceOrObservationId" => trace_media(store, project, input)?,
        "media.getById" => media_by_id(store, project, input)?,
        "automations.getAutomations" if input["eventSource"] == "monitor" => json!([{
            "id": monitors::NOTIFICATION_TRIGGER,
            "name": "Notification Center",
            "trigger": {"id": monitors::NOTIFICATION_TRIGGER, "eventSource": "monitor"},
            "action": {"id": monitors::NOTIFICATION_TRIGGER, "type": "DESKTOP_NOTIFICATION"},
        }]),
        "automations.getAutomations" => json!([]),
        "automations.count" => json!(if input["eventSource"] == "monitor" {
            1
        } else {
            0
        }),
        _ if name.starts_with("monitors.") => monitors::request(store, project, name, input)?,
        "scores.getScoreColumns" => dashboard::score_columns(store, project, input)?,
        _ if name.starts_with("scoreAnalytics.") => {
            score_analytics::request(store, project, name, input)?
        }
        _ if name.starts_with("scores.") || name.starts_with("scoreConfigs.") => {
            scores::request(store, project, name, input)?
        }
        "organizations.lastTraceByProject" => dashboard::last_trace_by_project(store)?,
        _ if name.starts_with("TableViewPresets.") => views::request(store, project, name, input)?,
        _ if name.starts_with("comments.") => comments::request(store, project, name, input)?,
        _ if name.starts_with("users.") => users::request(store, project, name, input)?,
        _ if name.starts_with("sessionViews.") => {
            session_views::request(store, project, name, input)?
        }
        _ if name.starts_with("annotationQueues.") || name.starts_with("annotationQueueItems.") => {
            annotation::request(store, project, name, input)?
        }
        _ if name.starts_with("llmApiKey.") || name.starts_with("organizationLlmApiKey.") => {
            playground::connection(store, project, name, input).await?
        }
        _ if name.starts_with("llmSchemas.") || name.starts_with("llmTools.") => {
            playground::saved_configuration(store, project, name, input)?
        }
        _ if name.starts_with("models.") || name.starts_with("organizationModels.") => {
            model_pricing::request(store, project, name, input)?
        }
        "projects.create" => json!(store.create_project(project_name(input, "name")?)?),
        "projects.deletionProtection" => projects::deletion_protection(store, project)?,
        "projects.delete" => projects::delete(store, project)?,
        "projects.visit" => {
            store.access(|conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO settings(key,value) VALUES('last-visited-project',?1)",
                    [project],
                )?;
                Ok(())
            })?;
            Value::Null
        }
        "projects.update" => {
            let name = project_name(input, "newName")?;
            store.transaction(|tx| {
                let duplicate = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE id<>?1 AND name=?2)",
                    params![project, name],
                    |r| r.get::<_, bool>(0),
                )?;
                if duplicate {
                    return Err(fail("CONFLICT", "A project with this name already exists"));
                }
                tx.execute(
                    "UPDATE projects SET name=?2 WHERE id=?1",
                    params![project, name],
                )?;
                Ok(json!(true))
            })?
        }
        "projects.environmentFilterOptions" => {
            let from = input.get("fromTimestamp").and_then(parse_time);
            store.access(|conn| {
                let mut query = conn.prepare(
                    "SELECT 'default' AS environment UNION
                     SELECT json_extract(data,'$.environment') FROM traces
                         WHERE project=?1 AND (?2 IS NULL OR start_ns>=?2)
                     UNION SELECT json_extract(data,'$.environment') FROM scores
                         WHERE project=?1 AND (?2 IS NULL OR created_ns>=?2)
                     ORDER BY environment",
                )?;
                let rows = query
                    .query_map(params![project, from], |row| {
                        row.get::<_, Option<String>>(0)
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(json!(
                    rows.into_iter()
                        .flatten()
                        .filter(|s| !s.is_empty())
                        .map(|environment| json!({ "environment": environment }))
                        .collect::<Vec<_>>()
                ))
            })?
        }
        "projectApiKeys.byProjectId" => json!(
            store
                .keys(project)?
                .into_iter()
                .filter(|key| key["kind"] == "sdk")
                .collect::<Vec<_>>()
        ),
        "projectApiKeys.create" => {
            if !input["role"].is_null() && input["role"] != "LEGACY_PROJECT_API_KEY" {
                bail!("This desktop workspace supports project SDK keys");
            }
            let expiry = if input["expiresAt"].is_null() {
                None
            } else {
                Some(
                    parse_time(&input["expiresAt"])
                        .filter(|time| *time > now_ns())
                        .ok_or_else(|| anyhow!("Expiration date must be in the future"))?,
                )
            };
            json!(store.create_key_with_attributes(
                project,
                "sdk",
                input["name"].as_str(),
                expiry
            )?)
        }
        "projectApiKeys.updateName" => {
            if !store.set_key_note(project, required(input, "keyId")?, required(input, "name")?)? {
                return Err(fail("NOT_FOUND", "API key not found"));
            }
            Value::Null
        }
        "projectApiKeys.delete" => {
            let id = required(input, "id")?;
            if !store
                .keys(project)?
                .iter()
                .any(|key| key["kind"] == "sdk" && key["id"] == id)
                || !store.revoke_key(project, id)?
            {
                return Err(fail("NOT_FOUND", "API key not found"));
            }
            Value::Null
        }
        _ if name.starts_with("dashboard.") || name.starts_with("dashboardWidgets.") => {
            dashboard::request(store, project, name, input)?
        }
        "experiments.items" | "experiments.itemsCount" | "experiments.batchIO" => {
            experiment_items::request(store, project, input, name)?
        }
        _ if name.starts_with("datasets.") || name.starts_with("experiments.") => {
            datasets::request(store, project, name, input)?
        }
        _ if gateway_connections::handles(name) => {
            gateway_connections::request(store, name, input).await?
        }
        _ if name.starts_with("aiGateway.") => gateway::request(store, name, input)?,
        _ if name.starts_with("topics.") => {
            topic_maps::request(store, project, name, input).await?
        }
        _ if name.starts_with("prompts.") || name.starts_with("skills.") => {
            versioned::request(store, project, name, input)?
        }
        _ => tracing::request(store, project, name, input)?,
    };
    Ok(value)
}

fn project_name<'a>(input: &'a Value, field: &str) -> Result<&'a str> {
    let name = required(input, field)?.trim();
    if name.len() > 128 || name.contains(['<', '>', '\0']) {
        bail!("Invalid project name");
    }
    Ok(name)
}

const MEDIA_TTL_SECONDS: i64 = 3600;

fn signed_media(
    tx: &rusqlite::Transaction<'_>,
    project: &str,
    id: &str,
    mime: &str,
    size: i64,
    now: i64,
) -> Result<Value> {
    let grant = uuid::Uuid::new_v4().to_string();
    let expiry = now + MEDIA_TTL_SECONDS * 1_000_000_000;
    tx.execute(
        "INSERT INTO media_read_grants(grant,project,media_id,expires_ns) VALUES(?1,?2,?3,?4)",
        params![grant, project, id, expiry],
    )?;
    Ok(json!({"mediaId":id,"contentType":mime,"contentLength":size,
        "url":format!("confuse-ui://workspace/api/confuse/media/{grant}"),"urlExpiry":iso(expiry)}))
}

fn media_by_id(store: &Store, project: &str, input: &Value) -> Result<Value> {
    use rusqlite::OptionalExtension;
    let id = required(input, "mediaId")?;
    store.transaction(|tx| {
        let (mime, size) = tx
            .query_row(
                "SELECT mime,size FROM media WHERE project=?1 AND id=?2 AND bytes IS NOT NULL",
                params![project, id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .ok_or_else(|| fail("NOT_FOUND", "Media asset not found"))?;
        let now = now_ns();
        tx.execute("DELETE FROM media_read_grants WHERE expires_ns<=?1", [now])?;
        let mut media = signed_media(tx, project, id, &mime, size, now)?;
        media["urlTtlSeconds"] = json!(MEDIA_TTL_SECONDS);
        Ok(media)
    })
}

fn trace_media(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let trace = required(input, "traceId")?;
    let observation = input["observationId"].as_str().unwrap_or_default();
    let now = now_ns();
    store.transaction(|tx| {
        let mut query = tx.prepare(
            "SELECT m.id,m.mime,m.size,l.field FROM media_trace_links l JOIN media m ON m.project=l.project AND m.id=l.media_id
                WHERE l.project=?1 AND l.trace=?2 AND l.observation=?3 AND m.bytes IS NOT NULL
             UNION ALL
             SELECT m.id,m.mime,m.size,'input' FROM media m WHERE m.project=?1 AND m.trace=?2 AND ?3=''
                AND m.bytes IS NOT NULL AND NOT EXISTS(
                    SELECT 1 FROM media_trace_links l WHERE l.project=m.project AND l.media_id=m.id)
             ORDER BY 1,4 LIMIT 500",
        )?;
        let matches=query.query_map(params![project,trace,observation],|row|
            Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?, row.get::<_,i64>(2)?, row.get::<_,String>(3)?))
        )?.collect::<rusqlite::Result<Vec<_>>>()?;
        tx.execute("DELETE FROM media_read_grants WHERE expires_ns<=?1",[now])?;
        let mut rows=Vec::with_capacity(matches.len());
        for (id,mime,size,field) in matches {
            let mut media = signed_media(tx, project, &id, &mime, size, now)?;
            media["field"] = json!(field);
            rows.push(media);
        }
        Ok(json!(rows))
    })
}

fn mark_dates(value: &Value, parent: &str, dates: &mut Vec<String>, topics: bool) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let path = if parent.is_empty() {
                    key.to_owned()
                } else {
                    format!("{parent}.{key}")
                };
                match key.as_str() {
                    "metadata" | "input" | "output" | "config" | "prompt" | "schema"
                    | "toolParameters" | "modelParameters" | "definition" => {}
                    "from" | "to"
                        if parent == "dateRange"
                            || (topics
                                && (parent.ends_with("window")
                                    || parent.ends_with("timeRange"))) =>
                    {
                        if parse_time(value).is_some() {
                            dates.push(path);
                        }
                    }
                    "value" if fields.get("type").is_some_and(|kind| kind == "datetime") => {
                        if parse_time(value).is_some() {
                            dates.push(path);
                        }
                    }
                    "timestamp" if topics && parent == "nextCursor" => {
                        if parse_time(value).is_some() {
                            dates.push(path);
                        }
                    }
                    "timestamp"
                    | "createdAt"
                    | "latestCreatedAt"
                    | "validFrom"
                    | "validTo"
                    | "datasetVersion"
                    | "updatedAt"
                    | "minTimestamp"
                    | "maxTimestamp"
                    | "startTime"
                    | "lastStartTimeTo"
                    | "endTime"
                    | "completionStartTime"
                    | "lastUsedAt"
                    | "firstUsed"
                    | "lastUsed"
                    | "expiresAt"
                    | "lastUpdatedAt"
                    | "severityChangedAt"
                    | "alertedAt"
                    | "nextRunAt"
                    | "lastCompletedAt"
                    | "blockedAt"
                    | "lastPublishedAt"
                    | "lastClaimedAt"
                    | "firstTrace"
                    | "lastTrace"
                    | "lockedAt"
                    | "completedAt"
                    | "finishedAt"
                    | "executionTraceFromTimestamp"
                    | "startedAt"
                    | "uploadedAt" => {
                        if !topics && value.is_string() && parse_time(value).is_some() {
                            dates.push(path);
                        }
                    }
                    _ => mark_dates(value, &path, dates, topics),
                }
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                let path = if parent.is_empty() {
                    index.to_string()
                } else {
                    format!("{parent}.{index}")
                };
                mark_dates(value, &path, dates, topics);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use tower::ServiceExt;

    #[tokio::test]
    async fn comments_and_annotation_queues_accept_retired_observation_ids() {
        use crate::model::{Observation, Record, Trace};
        use crate::store::DEFAULT_PROJECT;
        async fn call(store: &Store, procedure: &str, mut input: Value) -> Value {
            input["projectId"] = json!(DEFAULT_PROJECT);
            request(store, &json!({"procedure":procedure,"input":input}))
                .await
                .unwrap()
        }
        let store = Store::memory().unwrap();
        for (trace, id) in [
            ("one", "legacy"),
            ("two", "canonical"),
            ("three", "unrelated"),
        ] {
            store
                .ingest(
                    DEFAULT_PROJECT,
                    &[Record {
                        trace: Trace {
                            id: trace.to_owned(),
                            ..Default::default()
                        },
                        observation: Some(Observation {
                            id: id.to_owned(),
                            trace_id: trace.to_owned(),
                            ..Default::default()
                        }),
                        root: false,
                    }],
                )
                .unwrap();
        }
        store.transaction(|tx| {
            Store::remove_moved_observation(tx,DEFAULT_PROJECT,("one","legacy"),("two","canonical"))?;
            tx.execute(
                "INSERT INTO observation_aliases(project,old_id,old_trace,trace,id)
                 VALUES(?1,'ambiguous','one','two','canonical'),(?1,'ambiguous','three','three','unrelated')",
                [DEFAULT_PROJECT],
            )?;
            Ok(())
        }).unwrap();
        store
            .put_resource(
                DEFAULT_PROJECT,
                "annotation-queues",
                json!({"id":"review","name":"Review"}),
            )
            .unwrap();

        let target = |id| json!({"objectType":"OBSERVATION","objectId":id});
        let created = call(
            &store,
            "comments.create",
            json!({
                "objectType":"OBSERVATION","objectId":"legacy","content":"fixture comment",
            }),
        )
        .await;
        let comment = &created["data"];
        assert_eq!(comment["objectId"], "canonical");
        for id in ["legacy", "canonical"] {
            let result = call(&store, "comments.getByObjectId", target(id)).await;
            assert_eq!(result["data"], json!([comment]));
            let count = call(&store, "comments.getCountByObjectId", target(id)).await;
            assert_eq!(count["data"], json!([[id, 1]]));
            let counts = call(&store, "comments.getCountByObjectType", target(id)).await;
            assert_eq!(counts["data"], json!([["canonical", 1]]));
        }
        let assigned = call(
            &store,
            "annotationQueueItems.createMany",
            json!({
                "objectType":"OBSERVATION","objectIds":["legacy"],"queueId":"review",
            }),
        )
        .await;
        assert_eq!(assigned["data"]["createdCount"], 1);
        let canonical = call(&store, "annotationQueues.byObjectId", target("canonical")).await;
        assert_eq!(canonical["data"]["totalCount"], 1);
        assert_eq!(
            call(&store, "annotationQueues.byObjectId", target("legacy")).await,
            canonical
        );

        let ambiguous = store.put_resource(DEFAULT_PROJECT,"comments",json!({
            "objectType":"OBSERVATION","objectId":"ambiguous","content":"legacy ambiguous comment",
        })).unwrap();
        let read = call(&store, "comments.getByObjectId", target("ambiguous")).await;
        assert_eq!(read["data"], json!([ambiguous]));
        let mut delete = target("ambiguous");
        delete["commentId"] = comment["id"].clone();
        assert_eq!(
            call(&store, "comments.delete", delete).await["error"]["code"],
            "NOT_FOUND"
        );
        let mut delete = target("legacy");
        delete["commentId"] = comment["id"].clone();
        assert!(
            call(&store, "comments.delete", delete)
                .await
                .get("error")
                .is_none()
        );
        let count = call(&store, "comments.getCountByObjectId", target("legacy")).await;
        assert_eq!(count["data"], json!([["legacy", 0]]));

        // An older move could retain ID-only references at the original ID
        // when other evidence of their assignment was still present.
        let original = store.put_resource(DEFAULT_PROJECT, "comments", json!({
            "objectType":"OBSERVATION","objectId":"legacy","content":"retained original comment",
        })).unwrap();
        assert_eq!(
            call(&store, "comments.getByObjectId", target("legacy")).await["data"],
            json!([original])
        );
        assert_eq!(
            call(&store, "comments.getByObjectId", target("canonical")).await["data"],
            json!([])
        );
        let mut delete = target("legacy");
        delete["commentId"] = original["id"].clone();
        assert!(
            call(&store, "comments.delete", delete)
                .await
                .get("error")
                .is_none()
        );
        store.put_resource(DEFAULT_PROJECT, "annotation-items", json!({
            "objectType":"OBSERVATION","objectId":"legacy","queueId":"review","status":"PENDING",
        })).unwrap();
        let queues = call(&store, "annotationQueues.byObjectId", target("legacy")).await;
        assert_eq!(queues["data"]["totalCount"], 2);
    }

    #[tokio::test]
    async fn trace_deletion_preserves_media_moved_to_another_trace() {
        use crate::model::{Observation, Record, Trace};
        let content = b"moved-media";
        let project = crate::store::DEFAULT_PROJECT;
        for bulk in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("legacy.sqlite");
            let store = Store::open(&path).unwrap();
            store
                .ingest(
                    project,
                    &[
                        Record {
                            trace: Trace {
                                id: "old".to_owned(),
                                ..Default::default()
                            },
                            observation: None,
                            root: false,
                        },
                        Record {
                            trace: Trace {
                                id: "new".to_owned(),
                                ..Default::default()
                            },
                            observation: Some(Observation {
                                id: "moved".to_owned(),
                                trace_id: "new".to_owned(),
                                ..Default::default()
                            }),
                            root: false,
                        },
                    ],
                )
                .unwrap();
            store
                .transaction(|tx| {
                    tx.execute_batch(
                        "DROP TRIGGER delete_trace_media;
                     CREATE TRIGGER delete_trace_media AFTER DELETE ON traces
                     BEGIN DELETE FROM media WHERE project=old.project AND trace=old.id; END;
                     DELETE FROM settings WHERE key='store:observation-relocations';",
                    )?;
                    tx.execute(
                    "INSERT INTO media(project,id,trace,mime,size,digest,grant,expires_ns,bytes)
                     VALUES(?1,'attachment','old','image/png',?2,'digest','upload',?3,?4),
                           (?1,'old-only','old','image/png',?2,'digest','old-upload',?3,?4)",
                    params![project, content.len() as i64, i64::MAX, content],
                )?;
                    tx.execute(
                    "INSERT INTO media_trace_links VALUES(?1,'attachment','new','moved','output'),
                                                         (?1,'attachment','old','','input')",
                    [project],
                )?;
                    tx.execute(
                        "INSERT INTO media_read_grants VALUES('original',?1,'attachment',?2)",
                        params![project, i64::MAX],
                    )?;
                    Ok(())
                })
                .unwrap();
            drop(store);

            let store = Store::open(&path).unwrap();
            let app = crate::api::router(store.clone());
            if bulk {
                let response = request(
                    &store,
                    &json!({"procedure":"traces.deleteMany",
                    "input":{"projectId":project,"traceIds":["old"]}}),
                )
                .await
                .unwrap();
                assert!(response.get("error").is_none(), "{response}");
            } else {
                let key = store.create_key(project, "sdk").unwrap();
                let auth = STANDARD.encode(format!("{}:{}", key.public_key, key.secret_key));
                let response = app
                    .clone()
                    .oneshot(
                        Request::delete("/api/public/traces/old")
                            .header("authorization", format!("Basic {auth}"))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
            }
            assert!(store.trace(project, "old").unwrap().is_none());
            assert!(media_by_id(&store, project, &json!({"mediaId":"old-only"})).is_err());
            assert_eq!(
                trace_media(&store, project, &json!({"traceId":"old"})).unwrap(),
                json!([])
            );
            let rows = trace_media(
                &store,
                project,
                &json!({"traceId":"new","observationId":"moved"}),
            )
            .unwrap();
            assert_eq!(rows[0]["mediaId"], "attachment");
            let grant = rows[0]["url"].as_str().unwrap().rsplit('/').next().unwrap();
            for grant in ["original", grant] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::get(format!("/media-object/{grant}"))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    to_bytes(response.into_body(), 128).await.unwrap().as_ref(),
                    content
                );
            }
            assert!(store.delete_trace(project, "new").unwrap());
            let response = app
                .oneshot(
                    Request::get("/media-object/original")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn signed_media_is_read_only_and_scoped_to_its_trace_and_observation() {
        let store = Store::memory().unwrap();
        let project = crate::store::DEFAULT_PROJECT;
        let other = store.create_project("Other").unwrap();
        let content = b"synthetic-media";
        store
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO media(project,id,trace,mime,size,digest,grant,expires_ns,bytes)
                VALUES(?1,'fixture','trace','image/png',?2,'digest','upload-grant',?3,?4)",
                    params![
                        project,
                        content.len() as i64,
                        now_ns() + 1_000_000_000,
                        content
                    ],
                )?;
                tx.execute(
                    "INSERT INTO media_trace_links VALUES(?1,'fixture','trace','span','output')",
                    [project],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            trace_media(&store, project, &json!({"traceId":"trace"})).unwrap(),
            json!([])
        );
        assert_eq!(
            trace_media(
                &store,
                &other.id,
                &json!({"traceId":"trace","observationId":"span"})
            )
            .unwrap(),
            json!([])
        );
        let rows = trace_media(
            &store,
            project,
            &json!({"traceId":"trace","observationId":"span"}),
        )
        .unwrap();
        assert_eq!(rows[0]["field"], "output");
        let grant = rows[0]["url"]
            .as_str()
            .unwrap()
            .strip_prefix("confuse-ui://workspace/api/confuse/media/")
            .unwrap();
        let by_id = media_by_id(&store, project, &json!({"mediaId":"fixture"})).unwrap();
        assert_eq!(by_id["mediaId"], "fixture");
        assert_eq!(by_id["urlTtlSeconds"], MEDIA_TTL_SECONDS);
        assert!(media_by_id(&store, &other.id, &json!({"mediaId":"fixture"})).is_err());
        let router = crate::api::router(store.clone());
        let url = format!("/media-object/{grant}");
        let read = router
            .clone()
            .oneshot(Request::get(&url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(read.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(read.into_body(), 128).await.unwrap().as_ref(),
            content
        );
        let write = router
            .oneshot(Request::put(&url).body(Body::from("mutation")).unwrap())
            .await
            .unwrap();
        assert_eq!(write.status(), StatusCode::NOT_FOUND);
    }
}
