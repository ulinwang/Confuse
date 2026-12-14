use crate::{
    model::{iso, now_ns, parse_time},
    resources::string_list,
    store::Store,
};
use crate::{
    shared::query::{includes, paginate},
    shared::{fail, required},
};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MINUTE: i64 = 60_000_000_000;
pub(crate) const NOTIFICATION_TRIGGER: &str = "confuse-notifications";
const WINDOWS: [(&str, i64); 10] = [
    ("5m", 5),
    ("10m", 10),
    ("15m", 15),
    ("30m", 30),
    ("1h", 60),
    ("2h", 120),
    ("4h", 240),
    ("1d", 1440),
    ("2d", 2880),
    ("1w", 10080),
];

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    match name {
        "monitors.create" | "monitors.update" => {
            let previous = if name == "monitors.update" {
                Some(find(store, project, required(input, "id")?)?)
            } else {
                None
            };
            let mut row = previous.clone().unwrap_or_else(|| wire(json!({})));
            let old_status = row["status"].clone();
            for key in [
                "name",
                "view",
                "metric",
                "filters",
                "window",
                "thresholdOperator",
                "alertThreshold",
                "warningThreshold",
                "noData",
                "renotify",
                "status",
                "triggerIds",
                "tags",
            ] {
                if let Some(value) = input.get(key) {
                    row[key] = value.clone();
                }
            }
            validate(&row)?;
            row["active"] = json!(row["status"] == "ACTIVE");
            row["updatedBy"] = json!("confuse-local");
            row["nextCheckNs"] = json!(now_ns());
            row["nextRunAt"] = if row["active"] == true {
                json!(iso(now_ns()))
            } else {
                Value::Null
            };
            if old_status != row["status"] || previous.is_none() {
                row["severity"] = json!(if row["active"] == true {
                    "UNKNOWN"
                } else {
                    "PAUSED"
                });
                row["severityChangedAt"] = json!(iso(now_ns()));
            }
            Ok(wire(store.put_resource(project, "alerts", row)?))
        }
        "monitors.get" => find(store, project, required(input, "id")?),
        "monitors.suggestName" => Ok(json!(
            required(input, "description")?
                .trim()
                .chars()
                .take(200)
                .collect::<String>()
        )),
        "monitors.delete" => {
            let id = required(input, "id")?;
            let removed = store.transaction(|tx| {
                Ok(tx.execute(
                    "DELETE FROM resources WHERE project=?1 AND kind='alerts' AND id=?2",
                    params![project, id],
                )? > 0)
            })?;
            if !removed {
                return Err(fail("NOT_FOUND", "Alert not found"));
            }
            Ok(json!({"success": true}))
        }
        "monitors.all" | "monitors.count" | "monitors.hasAny" => {
            let mut rows = list(store, project)?;
            if name == "monitors.count" {
                return Ok(json!({"count": rows.len()}));
            }
            if name == "monitors.hasAny" {
                return Ok(json!(!rows.is_empty()));
            }
            rows.retain(|row| monitor_filters(row, &input["filter"]));
            let total = rows.len();
            let mut page = input.clone();
            page["page"] = json!(input["page"].as_u64().unwrap_or(1).saturating_sub(1));
            Ok(json!({"monitors": paginate(rows,&page)?, "totalCount": total}))
        }
        "monitors.getFilterOptions" => {
            let rows = list(store, project)?;
            let tags = rows
                .iter()
                .flat_map(|row| string_list(&row["tags"]))
                .collect::<BTreeSet<_>>();
            let evaluators = store.resources(project, "evaluators")?;
            Ok(json!({
                "tags": tags.into_iter().map(|value| json!({"value":value})).collect::<Vec<_>>(),
                "evaluators": evaluators.into_iter().filter(|entry| rows.iter().any(|row| {
                    entry["id"].as_str().is_some_and(|id| matches_evaluator(row, id))
                })).map(|entry| json!({"value":entry["id"],"displayValue":entry["name"]})).collect::<Vec<_>>(),
            }))
        }
        "monitors.linkedEvaluatorAlerts" | "monitors.linkedAllEvaluatorSpendAlerts" => {
            let evaluator = if name == "monitors.linkedEvaluatorAlerts" {
                Some(required(input, "evaluatorId")?)
            } else {
                None
            };
            let mut rows = list(store, project)?;
            rows.retain(|row| {
                if let Some(id) = evaluator {
                    return matches_evaluator(row, id);
                }
                row["view"] == "observations"
                    && row["metric"]["measure"] == "totalCost"
                    && row["metric"]["aggregation"] == "sum"
                    && row["filters"].as_array().is_some_and(|filters| {
                        filters.iter().any(|f| {
                            f["column"] == "evaluatorId" && f["operator"] == "is not empty"
                        }) && filters.iter().any(|f| {
                            f["column"] == "isEvaluatorTest"
                                && f["value"] == false
                                && f["operator"] == "="
                        })
                    })
            });
            let more = rows.len() > 20;
            rows.truncate(20);
            Ok(json!({"data": rows, "hasMore": more}))
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn list(store: &Store, project: &str) -> Result<Vec<Value>> {
    let mut rows: Vec<_> = store
        .resources(project, "alerts")?
        .into_iter()
        .map(wire)
        .collect();
    rows.sort_by(|a, b| b["updatedAt"].as_str().cmp(&a["updatedAt"].as_str()));
    Ok(rows)
}

fn find(store: &Store, project: &str, id: &str) -> Result<Value> {
    store
        .resource(project, "alerts", id)?
        .filter(|row| row["id"] == id)
        .map(wire)
        .ok_or_else(|| fail("NOT_FOUND", "Alert not found"))
}

fn wire(mut row: Value) -> Value {
    let fields = row.as_object_mut().expect("alert resource");
    let legacy = !fields.contains_key("window");
    if legacy {
        let minutes = fields
            .get("windowMinutes")
            .and_then(Value::as_i64)
            .unwrap_or(60);
        let window = WINDOWS
            .iter()
            .min_by_key(|(_, duration)| minutes.abs_diff(*duration))
            .unwrap()
            .0;
        let comparator = if fields
            .get("comparator")
            .is_some_and(|value| value == "below")
        {
            "LT"
        } else {
            "GT"
        };
        let active = fields.get("active").is_none_or(|value| value != false);
        let severity = if !active {
            "PAUSED"
        } else if fields.get("triggered").is_some_and(|value| value == true) {
            "ALERT"
        } else {
            "UNKNOWN"
        };
        let defaults = json!({
            "view":"observations","filters":[],"window":window,
            "metric":{"measure":fields.get("measure").and_then(Value::as_str).unwrap_or("count"),
                      "aggregation":fields.get("aggregation").and_then(Value::as_str).unwrap_or("count")},
            "thresholdOperator":comparator,"alertThreshold":fields.get("threshold").and_then(Value::as_f64).unwrap_or(0.0),
            "warningThreshold":null,"tags":[],"triggerIds":[NOTIFICATION_TRIGGER],
            "createdBy":"confuse-local","updatedBy":"confuse-local",
            "status":if active {"ACTIVE"} else {"PAUSED"},"severity":severity,
            "noData":{"mode":"SUBSTITUTE_ZERO"},"renotify":{"mode":"OFF"},
        });
        for (key, value) in defaults.as_object().unwrap() {
            fields.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    for field in [
        "severityChangedAt",
        "alertedAt",
        "nextRunAt",
        "lastPublishedAt",
        "lastClaimedAt",
        "lastCompletedAt",
    ] {
        fields.entry(field).or_insert(Value::Null);
    }
    row
}

fn validate(row: &Value) -> Result<()> {
    if required(row, "name")?.len() > 200 {
        bail!("Alert name is too long");
    }
    if !WINDOWS.iter().any(|(window, _)| row["window"] == *window)
        || !matches!(
            row["view"].as_str(),
            Some("observations" | "scores-numeric" | "scores-boolean" | "scores-categorical")
        )
        || !matches!(row["status"].as_str(), Some("ACTIVE" | "PAUSED"))
        || row["filters"].as_array().is_none()
        || string_list(&row["triggerIds"]) != [NOTIFICATION_TRIGGER]
    {
        bail!("Invalid alert configuration");
    }
    required(&row["metric"], "measure")?;
    if !matches!(
        row["metric"]["aggregation"].as_str(),
        Some(
            "count"
                | "uniq"
                | "sum"
                | "avg"
                | "min"
                | "max"
                | "p50"
                | "p75"
                | "p90"
                | "p95"
                | "p99"
        )
    ) {
        bail!("Invalid alert aggregation");
    }
    let alert = row["alertThreshold"]
        .as_f64()
        .context("Alert threshold is required")?;
    let operator = required(row, "thresholdOperator")?;
    if !matches!(operator, "GT" | "GTE" | "LT" | "LTE" | "EQ" | "NEQ") {
        bail!("Invalid threshold operator");
    }
    if let Some(warning) = row["warningThreshold"].as_f64()
        && (!matches!(operator, "GT" | "GTE" | "LT" | "LTE")
            || !violates(alert, operator, warning)
            || alert == warning)
    {
        bail!("Warning threshold must be less severe than the alert threshold");
    }
    Ok(())
}

fn monitor_filters(row: &Value, filters: &Value) -> bool {
    filters.as_array().is_none_or(|filters| {
        filters.iter().all(|filter| {
            if filter["column"] != "evaluatorId" {
                return includes(row, &json!([filter]));
            }
            let matched = string_list(&filter["value"])
                .iter()
                .any(|id| matches_evaluator(row, id));
            matched != (filter["operator"] == "none of")
        })
    })
}

fn matches_evaluator(row: &Value, id: &str) -> bool {
    row["filters"].as_array().is_some_and(|filters| {
        filters.iter().any(|filter| {
            filter["column"] == "evaluatorId"
                && ((filter["operator"] == "=" && filter["value"] == id)
                    || (filter["operator"] == "any of"
                        && filter["value"]
                            .as_array()
                            .is_some_and(|options| options.iter().any(|value| value == id))))
        })
    })
}

fn violates(value: f64, operator: &str, threshold: f64) -> bool {
    match operator {
        "GT" => value > threshold,
        "GTE" => value >= threshold,
        "LT" => value < threshold,
        "LTE" => value <= threshold,
        "EQ" => value == threshold,
        "NEQ" => value != threshold,
        _ => false,
    }
}

fn poll(store: &Store, project: &str, row: &Value, now: i64) -> Result<()> {
    if row["status"] != "ACTIVE" || row["nextCheckNs"].as_i64().is_some_and(|due| due > now) {
        return Ok(());
    }
    let Some((_, window)) = WINDOWS.iter().find(|(name, _)| row["window"] == *name) else {
        return Ok(());
    };
    let metric = &row["metric"];
    let data = store.metrics(
        project,
        &json!({
            "view":row["view"],"fromTimestamp":iso(now-window*MINUTE),"toTimestamp":iso(now),
            "metrics":[metric],"filters":row["filters"],
        }),
    )?;
    let column = format!(
        "{}_{}",
        required(metric, "aggregation")?,
        required(metric, "measure")?
    );
    let value = data["data"][0][&column].as_f64();
    let mode = row["noData"]["mode"].as_str().unwrap_or("SUBSTITUTE_ZERO");
    let previous = row["severity"].as_str().unwrap_or("UNKNOWN");
    let severity = if let Some(value) = value.or_else(|| (mode == "SUBSTITUTE_ZERO").then_some(0.0))
    {
        let operator = required(row, "thresholdOperator")?;
        if violates(
            value,
            operator,
            row["alertThreshold"]
                .as_f64()
                .context("Missing alert threshold")?,
        ) {
            "ALERT"
        } else if row["warningThreshold"]
            .as_f64()
            .is_some_and(|threshold| violates(value, operator, threshold))
        {
            "WARNING"
        } else {
            "OK"
        }
    } else {
        match mode {
            "SUBSTITUTE_OK" => "OK",
            "LAST_SEVERITY" => previous,
            _ => "NO_DATA",
        }
    };
    let changed = severity != previous;
    let last_time = parse_time(&row["alertedAt"]).unwrap_or_default();
    let renotify = row["renotify"]["intervalMinutes"]
        .as_i64()
        .filter(|_| row["renotify"]["mode"] == "EVERY");
    let notify = match severity {
        "ALERT" | "WARNING" => {
            changed
                || renotify.is_some_and(|minutes| {
                    now.saturating_sub(last_time) >= minutes.clamp(1, 10080) * MINUTE
                })
        }
        "NO_DATA" if mode == "NOTIFY_NO_DATA" => {
            let since = if changed {
                now
            } else {
                parse_time(&row["severityChangedAt"]).unwrap_or(now)
            };
            let minutes = row["noData"]["intervalMinutes"]
                .as_i64()
                .unwrap_or(1)
                .clamp(1, 1440);
            now.saturating_sub(since.max(last_time)) >= minutes * MINUTE
        }
        _ => false,
    };
    let id = required(row, "id")?;
    let mut updated = row.clone();
    updated["severity"] = json!(severity);
    updated["lastValue"] = json!(value);
    updated["lastCompletedAt"] = json!(iso(now));
    updated["nextCheckNs"] = json!(now + MINUTE);
    updated["nextRunAt"] = json!(iso(now + MINUTE));
    if changed {
        updated["severityChangedAt"] = json!(iso(now));
    }
    if notify {
        updated["alertedAt"] = json!(iso(now));
    }
    store.transaction(|tx| {
        let applied = tx.execute(
            "UPDATE resources SET data=?4 WHERE project=?1 AND kind='alerts' AND id=?2 AND data=?3",
            params![project, id, row.to_string(), updated.to_string()],
        )?;
        if applied > 0 && notify {
            let detail = value.map_or_else(
                || "No data".to_owned(),
                |value| format!("{column} · {value:.2}"),
            );
            Store::write_notification(
                tx,
                project,
                required(row, "name")?,
                &detail,
                "warning",
                Some(id),
                true,
            )?;
        }
        Ok(())
    })
}

pub(crate) fn poll_alerts(store: &Store, project: &str) -> Result<()> {
    for item in store
        .resources(project, "alerts")?
        .into_iter()
        .filter(|row| row["active"] != false)
    {
        let now = now_ns();
        if item["window"].is_string() {
            poll(store, project, &item, now)?;
            continue;
        }
        if item["nextCheckNs"].as_i64().is_some_and(|due| due > now) {
            continue;
        }
        let window = item["windowMinutes"].as_i64().unwrap_or(60).clamp(1, 43200);
        let measure = item["measure"].as_str().unwrap_or("count");
        let aggregation = item["aggregation"].as_str().unwrap_or("count");
        let value = store.metrics(
            project,
            &json!({"view":"observations",
            "fromTimestamp":iso(now-window*60_000_000_000),"toTimestamp":iso(now),
            "metrics":[{"measure":measure,"aggregation":aggregation}]}),
        )?;
        let key = format!("{aggregation}_{measure}");
        let value = value["data"][0][key.as_str()].as_f64().unwrap_or(0.0);
        let threshold = item["threshold"].as_f64().unwrap_or_default();
        let triggered = if item["comparator"] == "below" {
            value < threshold
        } else {
            value > threshold
        };
        if triggered && item["triggered"] != true {
            store.notify(
                project,
                item["name"].as_str().unwrap_or("Metric alert"),
                &format!("{measure} · {value:.2}"),
                "warning",
                item["id"].as_str(),
                true,
            )?;
        }
        store.put_resource(
            project,
            "alerts",
            json!({"id":item["id"],"triggered":triggered,
            "nextCheckNs":now+60_000_000_000_i64,"lastValue":value}),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_alert_persists_one_notification_and_pause_stops_checks() {
        let store = Store::memory().unwrap();
        let project = crate::store::DEFAULT_PROJECT;
        let row = request(&store, project, "monitors.create", &json!({
            "name":"Fixture volume alert", "alertThreshold":-1, "window":"5m",
            "metric":{"measure":"count","aggregation":"count"}, "triggerIds":[NOTIFICATION_TRIGGER],
        })).unwrap();
        let now = now_ns();
        poll(&store, project, &row, now).unwrap();
        poll(&store, project, &row, now).unwrap();
        let id = row["id"].as_str().unwrap();
        assert_eq!(find(&store, project, id).unwrap()["severity"], "ALERT");
        assert_eq!(store.notifications(project).unwrap().len(), 1);
        let paused = request(
            &store,
            project,
            "monitors.update",
            &json!({"id":id,"status":"PAUSED"}),
        )
        .unwrap();
        assert!(paused["nextRunAt"].is_null());
        poll(&store, project, &paused, now + 2 * MINUTE).unwrap();
        assert_eq!(find(&store, project, id).unwrap()["severity"], "PAUSED");
        assert_eq!(store.notifications(project).unwrap().len(), 1);
    }
}
