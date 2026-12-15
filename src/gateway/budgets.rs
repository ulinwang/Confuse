use crate::shared::query::paginate;
use crate::{
    model::now_ns,
    resources::string_list,
    shared::{fail, required},
    store::{DEFAULT_PROJECT, Store},
};
use anyhow::{Context, Result, bail};
use chrono::{Datelike, Days, Utc};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const BUDGETS: &str = "gateway-budgets";
const API_KEY: &str = "API_KEY";
const USER: &str = "USER";
const ORGANIZATION: &str = "ORGANIZATION";
const OWNER: &str = "confuse-local";
const DEFAULT: &str = "";
const MAX_SUBJECTS: usize = 1000;

fn id(scope: &str, subject: &str) -> String {
    format!("{scope}:{subject}")
}

fn load(store: &Store, scope: &str, subject: &str) -> Result<Value> {
    Ok(store
        .resource(DEFAULT_PROJECT, BUDGETS, &id(scope, subject))?
        .unwrap_or_default())
}

pub(super) fn own_key_limit(store: &Store, id: &str) -> Result<Value> {
    Ok(dto(&load(store, API_KEY, id)?))
}

pub(super) fn has_limits(store: &Store) -> Result<bool> {
    store.access(|conn| {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2)",
            params![DEFAULT_PROJECT, BUDGETS],
            |row| row.get(0),
        )?)
    })
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "aiGateway.getApiKeysSpend"
            | "aiGateway.listBudgets"
            | "aiGateway.listMatchingBudgetSubjects"
            | "aiGateway.getDefaultSpendLimits"
            | "aiGateway.getOrganizationSpendLimit"
            | "aiGateway.setSpendLimits"
            | "aiGateway.createSpendLimits"
            | "aiGateway.resetSpendLimit"
            | "aiGateway.setDefaultSpendLimit"
            | "aiGateway.setOrganizationSpendLimit"
    )
}

pub(super) fn request(store: &Store, config: &Value, name: &str, input: &Value) -> Result<Value> {
    let recording = recording_available(config);
    match name {
        "aiGateway.getDefaultSpendLimits" => {
            Ok(json!({"API_KEY":dto(&load(store,API_KEY,DEFAULT)?),
            "USER":dto(&load(store,USER,DEFAULT)?)}))
        }
        "aiGateway.getOrganizationSpendLimit" => {
            let limit = load(store, ORGANIZATION, DEFAULT)?;
            if limit.is_null() {
                return Ok(Value::Null);
            }
            let spent = recording
                .then(|| spent(store, &limit, ORGANIZATION, DEFAULT))
                .transpose()?;
            Ok(json!({"spendLimit":dto(&limit),"spentUsd":spent}))
        }
        "aiGateway.setOrganizationSpendLimit" | "aiGateway.setDefaultSpendLimit" => {
            let scope = if name == "aiGateway.setOrganizationSpendLimit" {
                ORGANIZATION
            } else {
                scope(input)?
            };
            let value = validate(&input["spendLimit"], recording)?;
            store.transaction(|tx| set(tx, scope, DEFAULT, &value, false))?;
            Ok(Value::Null)
        }
        "aiGateway.getApiKeysSpend" => {
            let ids = string_list(&input["apiKeyIds"]);
            if ids.len() > 100 {
                bail!("Choose at most 100 Gateway keys");
            }
            let fallback = load(store, API_KEY, DEFAULT)?;
            let mut results = Vec::new();
            if recording {
                for key in subjects(store, API_KEY)?
                    .into_iter()
                    .filter(|target| ids.iter().any(|id| target["id"] == *id))
                {
                    let id = required(&key, "id")?;
                    let own = load(store, API_KEY, id)?;
                    let selected = if own.is_null() { &fallback } else { &own };
                    if !selected.is_null() {
                        results.push(json!({"id":id,"spentUsd":spent(store,selected,API_KEY,id)?}));
                    }
                }
            }
            Ok(json!({"available":recording,"apiKeys":results}))
        }
        "aiGateway.listBudgets" | "aiGateway.listMatchingBudgetSubjects" => {
            let filtered = rows(store, scope(input)?, input, recording)?;
            if name == "aiGateway.listMatchingBudgetSubjects" {
                return Ok(json!(
                    filtered
                        .iter()
                        .map(|row| json!({"id":row["id"],"name":row["name"]}))
                        .collect::<Vec<_>>()
                ));
            }
            let count = filtered.len();
            Ok(json!({"rows":paginate(filtered,input)?,"totalCount":count}))
        }
        "aiGateway.setSpendLimits" | "aiGateway.createSpendLimits" => {
            let scope = scope(input)?;
            let create = name == "aiGateway.createSpendLimits";
            let value = validate(&input["spendLimit"], recording)?;
            if create && value.is_null() {
                bail!("Enter a Gateway budget");
            }
            let ids = if input["subjects"]["type"] == "matching" {
                rows(store, scope, &input["subjects"], recording)?
                    .iter()
                    .filter_map(|row| row["id"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            } else {
                string_list(if create {
                    &input["subjectIds"]
                } else {
                    &input["subjects"]["subjectIds"]
                })
            };
            if ids.is_empty() || ids.len() > MAX_SUBJECTS {
                bail!("Choose between 1 and 1000 budget subjects");
            }
            let known = subjects(store, scope)?;
            store.transaction(|tx| {
                for id in ids.iter().collect::<BTreeSet<_>>() {
                    if !known.iter().any(|target| target["id"] == id.as_str()) {
                        return Err(fail("NOT_FOUND", "Budget subject not found"));
                    }
                    if create && exists_in(tx, scope, id)? {
                        return Err(fail("CONFLICT", "A selected subject already has a budget"));
                    }
                    set(tx, scope, id, &value, false)?;
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }
        "aiGateway.resetSpendLimit" => {
            let scope = scope(input)?;
            let id = required(input, "subjectId")?;
            if !subjects(store, scope)?
                .iter()
                .any(|target| target["id"] == id)
            {
                return Err(fail("NOT_FOUND", "Budget subject not found"));
            }
            let own = load(store, scope, id)?;
            let current = if own.is_null() {
                load(store, scope, DEFAULT)?
            } else {
                own
            };
            if current.is_null() {
                return Err(fail("NOT_FOUND", "Budget not found"));
            }
            store.transaction(|tx| set(tx, scope, id, &current, true))?;
            Ok(Value::Null)
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn scope(input: &Value) -> Result<&str> {
    let scope = required(input, "scope")?;
    if !matches!(scope, API_KEY | USER) {
        bail!("Choose API key or user budgets");
    }
    Ok(scope)
}

pub(super) fn recording_available(config: &Value) -> bool {
    config["ingestionMode"] != "NONE" && config["defaultIngestionProjectId"].is_string()
}

pub(super) fn validate(input: &Value, recording: bool) -> Result<Value> {
    if input.is_null() {
        return Ok(Value::Null);
    }
    if !recording {
        bail!("Choose a project to record Gateway usage before adding a budget");
    }
    let interval = required(input, "interval")?;
    if !matches!(interval, "DAILY" | "WEEKLY" | "MONTHLY" | "TOTAL") {
        bail!("Invalid budget period");
    }
    let limit = input["limitUsd"]
        .as_f64()
        .filter(|amount| *amount > 0. && *amount <= 1_000_000_000.)
        .context("Invalid budget amount")?;
    let thresholds = if let Some(values) = input.get("alertThresholds") {
        let values = values
            .as_array()
            .context("Invalid budget alert thresholds")?;
        let mut result = BTreeSet::new();
        for value in values {
            result.insert(
                value
                    .as_u64()
                    .filter(|n| matches!(n, 85 | 95 | 100))
                    .context("Invalid budget alert threshold")?,
            );
        }
        Some(result)
    } else {
        None
    };
    Ok(json!({"interval":interval,"limitUsd":limit,"alertThresholds":thresholds}))
}

pub(super) fn set_key(tx: &Transaction<'_>, key: &str, value: &Value) -> Result<()> {
    set(tx, API_KEY, key, value, false)
}

fn exists_in(tx: &Transaction<'_>, scope: &str, subject: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND id=?3)",
        params![DEFAULT_PROJECT, BUDGETS, id(scope, subject)],
        |row| row.get(0),
    )?)
}

fn set(tx: &Transaction<'_>, scope: &str, subject: &str, value: &Value, reset: bool) -> Result<()> {
    let id = id(scope, subject);
    if value.is_null() {
        tx.execute(
            "DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
            params![DEFAULT_PROJECT, BUDGETS, id],
        )?;
        return Ok(());
    }
    let mut row = json!({"id":id,"scope":scope,"subjectId":subject,"limitUsd":value["limitUsd"],"interval":value["interval"]});
    if reset {
        row["countingSinceNs"] = json!(now_ns());
    }
    if value["alertThresholds"].is_array() {
        row["alertThresholds"] = value["alertThresholds"].clone();
    }
    Store::write_resource(tx, DEFAULT_PROJECT, BUDGETS, row)?;
    Ok(())
}

fn dto(value: &Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    json!({"interval":value["interval"],"limitUsd":value["limitUsd"],
        "alertThresholds":value.get("alertThresholds").cloned().unwrap_or_else(||json!([100]))})
}

fn subjects(store: &Store, scope: &str) -> Result<Vec<Value>> {
    let user = json!({"id":OWNER,"name":"Local","email":null,"image":null});
    if scope == USER {
        return Ok(vec![json!({"id":OWNER,"name":"Local","user":user})]);
    }
    store.access(|conn| {
        let mut stmt = conn.prepare("SELECT keys.id,note,display,COALESCE(issued_as='serviceAccount',0)
            FROM keys JOIN workspace_gateway_keys key ON key.id=keys.id
            LEFT JOIN key_attributes ON key_attributes.id=keys.id
            LEFT JOIN gateway_key_settings ON gateway_key_settings.id=keys.id ORDER BY keys.created_ns DESC,keys.id")?;
        Ok(stmt.query_map([],|row| {
            let name = row.get::<_,Option<String>>(1)?.unwrap_or(row.get(2)?);
            Ok(json!({"id":row.get::<_,String>(0)?,"name":name,"user":if row.get::<_,bool>(3)?{Value::Null}else{user.clone()}}))
        })?.collect::<rusqlite::Result<_>>()?)
    })
}

fn rows(store: &Store, scope: &str, input: &Value, recording: bool) -> Result<Vec<Value>> {
    let fallback = load(store, scope, DEFAULT)?;
    let search = input["searchQuery"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let filter = input["status"].as_str().unwrap_or("all");
    let mut rows = Vec::new();
    for mut row in subjects(store, scope)? {
        if !row["name"]
            .as_str()
            .is_some_and(|name| name.to_lowercase().contains(&search))
        {
            continue;
        }
        let id = required(&row, "id")?;
        let own = load(store, scope, id)?;
        let is_default = own.is_null() && !fallback.is_null();
        let applied = if is_default { &fallback } else { &own };
        let spend = (recording && !applied.is_null())
            .then(|| spent(store, applied, scope, id))
            .transpose()?;
        let visible = match filter {
            "all" => true,
            "budgeted" => !own.is_null(),
            "default" => is_default,
            "unlimited" => applied.is_null(),
            "exceeded" => spend
                .zip(applied["limitUsd"].as_f64())
                .is_some_and(|(spent, limit)| spent >= limit),
            _ => bail!("Invalid budget filter"),
        };
        if visible {
            row["subjectId"] = json!(id);
            row["isDefault"] = json!(is_default);
            row["spendLimit"] = dto(applied);
            row["isEditable"] = json!(true);
            if let Some(spend) = spend {
                row["spentUsd"] = json!(spend);
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

fn window(limit: &Value) -> i64 {
    let today = Utc::now().date_naive();
    let start = match limit["interval"].as_str() {
        Some("DAILY") => Some(today),
        Some("WEEKLY") => {
            today.checked_sub_days(Days::new(today.weekday().num_days_from_monday().into()))
        }
        Some("MONTHLY") => today.with_day(1),
        _ => None,
    };
    let start = start
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .and_then(|time| time.and_utc().timestamp_nanos_opt())
        .unwrap_or(0);
    start.max(limit["countingSinceNs"].as_i64().unwrap_or(0))
}

fn spent(store: &Store, limit: &Value, scope: &str, subject: &str) -> Result<f64> {
    store.access(|conn| Ok(conn.query_row("SELECT COALESCE(SUM(CAST(json_extract(o.data,'$.cost.total') AS REAL)),0.)
        FROM observations o JOIN traces t ON t.project=o.project AND t.id=o.trace
        WHERE t.source='Gateway' AND o.start_ns>=?1 AND json_extract(o.data,'$.metadata.gatewayWorkspaceKey')=1
        AND (?2='ORGANIZATION' OR (?2='API_KEY' AND json_extract(o.data,'$.metadata.aiGatewayKeyId')=?3)
            OR (?2='USER' AND json_extract(o.data,'$.metadata.aiGatewayKeyOwnerUserId')=?3))",
        params![window(limit),scope,subject],|row|row.get(0))?))
}

fn effective(store: &Store, scope: &str, subject: &str) -> Result<Value> {
    let own = load(store, scope, subject)?;
    if own.is_null() {
        load(store, scope, DEFAULT)
    } else {
        Ok(own)
    }
}

fn active(
    store: &Store,
    key: &str,
    service_account: bool,
) -> Result<Vec<(&'static str, String, Value)>> {
    let mut limits = vec![
        (API_KEY, key.to_owned(), effective(store, API_KEY, key)?),
        (
            ORGANIZATION,
            DEFAULT.to_owned(),
            load(store, ORGANIZATION, DEFAULT)?,
        ),
    ];
    if !service_account {
        limits.push((USER, OWNER.to_owned(), effective(store, USER, OWNER)?));
    }
    limits.retain(|(_, _, limit)| !limit.is_null());
    Ok(limits)
}

pub(crate) fn exceeded(store: &Store, key: &str, service_account: bool) -> Result<bool> {
    if !has_limits(store)? {
        return Ok(false);
    }
    for (scope, id, limit) in active(store, key, service_account)? {
        if spent(store, &limit, scope, &id)? >= limit["limitUsd"].as_f64().unwrap_or(f64::MAX) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn notify(store: &Store, project: &str, key: &str, service_account: bool) -> Result<()> {
    if !has_limits(store)? {
        return Ok(());
    }
    for (scope, subject, limit) in active(store, key, service_account)? {
        let spent = spent(store, &limit, scope, &subject)?;
        let limit_usd = limit["limitUsd"].as_f64().unwrap_or(f64::MAX);
        let thresholds = dto(&limit);
        for threshold in thresholds["alertThresholds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
        {
            if spent < threshold as f64 * limit_usd / 100. {
                continue;
            }
            let category = match scope {
                API_KEY => "API key",
                USER => "Local user",
                _ => "Workspace",
            };
            let fingerprint = format!(
                "gateway-budget:{scope}:{subject}:{}:{limit_usd}:{threshold}",
                window(&limit)
            );
            let message = format!("{category} has used {threshold}% of its Gateway budget.");
            store.access(|conn| {
                conn.execute("INSERT OR IGNORE INTO notifications(project,title,message,level,created_ns,fingerprint)
                    VALUES(?1,'AI Gateway budget',?2,'warning',?3,?4)", params![project,message,now_ns(),fingerprint])?;
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{Completion, metrics, record_completion};

    #[test]
    fn cached_input_does_not_exhaust_a_gateway_budget_early() -> Result<()> {
        let store = Store::memory()?;
        let key = "fixture";
        let limit = json!({"interval":"TOTAL","limitUsd":0.002});
        store.transaction(|tx| set_key(tx, key, &limit))?;
        for count in 1..=2 {
            record_completion(
                &store,
                DEFAULT_PROJECT,
                Completion {
                    source: "Gateway",
                    name: "messages".into(),
                    start: now_ns(),
                    model: Some("claude-haiku-5-5".into()),
                    usage: metrics(
                        &json!({"input_tokens":10_000,"cache_read_input_tokens":50_000}),
                    ),
                    metadata: json!({"gatewayWorkspaceKey":true,"aiGatewayKeyId":key}),
                    ..Default::default()
                },
            )?;
            let actual = spent(&store, &limit, API_KEY, key)?;
            assert!((actual - f64::from(count) * 0.0015).abs() < 1e-12);
            assert_eq!(exceeded(&store, key, false)?, count == 2);
        }
        Ok(())
    }
}
