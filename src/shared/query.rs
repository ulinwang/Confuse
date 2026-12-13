use crate::{model::parse_time, resources::matches_filters};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::cmp::Ordering;

pub(crate) fn matches_search(row: &Value, input: &Value) -> bool {
    let Some(query) = input["searchQuery"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
    else {
        return true;
    };
    let query = query.to_lowercase();
    let search = input["searchType"].as_array();
    if search.is_none_or(Vec::is_empty) {
        return row.to_string().to_lowercase().contains(&query);
    }
    let search = search.expect("checked nonempty");
    [
        ["id", "traceId"].as_slice(),
        &["input", "output", "metadata"],
        &["name", "traceName", "userId", "sessionId", "tags"],
    ]
    .into_iter()
    .zip(["id", "io", "name"])
    .any(|(keys, kind)| {
        search.iter().any(|mode| {
            mode.as_str()
                .is_some_and(|text| text.eq_ignore_ascii_case(kind))
        }) && keys
            .iter()
            .any(|key| row[*key].to_string().to_lowercase().contains(&query))
    })
}

pub(crate) fn includes(row: &Value, conditions: &Value) -> bool {
    conditions.as_array().is_none_or(|filters| {
        filters.iter().all(|filter| {
            let column = filter["column"].as_str().unwrap_or_default();
            let key = match column {
                "Timestamp" => "timestamp",
                "Start Time" => "startTime",
                "Created At" => "createdAt",
                "Name" => "name",
                "Tags" => "tags",
                "Environment" => "environment",
                "User ID" => "userId",
                "Session ID" => "sessionId",
                "Trace ID" => "traceId",
                other => other,
            };
            let operand = &filter["value"];
            let value = &row[key];
            let operator = filter["operator"].as_str().unwrap_or("=");
            if key == "topics" && filter["type"] == "categoryOptions" {
                let names = filter["key"]
                    .as_str()
                    .and_then(|facet| value[facet].as_array());
                let intersects = names
                    .zip(operand.as_array())
                    .is_some_and(|(names, requested)| {
                        requested.iter().any(|topic| names.contains(topic))
                    });
                return match operator {
                    "any of" => intersects,
                    "none of" => !intersects,
                    _ => false,
                };
            }
            if filter["type"] == "datetime" {
                return parse_time(value)
                    .zip(parse_time(operand))
                    .is_some_and(|(left, right)| compare(left.cmp(&right), operator));
            }
            if let (Some(values), Some(desired)) = (value.as_array(), operand.as_array()) {
                return match operator {
                    "any of" | "in" => desired.iter().any(|part| values.contains(part)),
                    "all of" => desired.iter().all(|part| values.contains(part)),
                    "none of" | "not in" => desired.iter().all(|part| !values.contains(part)),
                    _ => value == operand,
                };
            }
            if operator == "is null" {
                return value.is_null();
            }
            if operator == "is not null" {
                return !value.is_null();
            }
            let mut normalized = filter.clone();
            normalized["column"] = json!(key);
            matches_filters(row, &json!([normalized]))
        })
    })
}

fn compare(order: Ordering, operator: &str) -> bool {
    match operator {
        "=" => order.is_eq(),
        "!=" => !order.is_eq(),
        ">" => order.is_gt(),
        ">=" => order.is_ge(),
        "<" => order.is_lt(),
        "<=" => order.is_le(),
        _ => false,
    }
}

pub(crate) fn pagination(input: &Value) -> Result<(usize, usize)> {
    let page = input["page"].as_u64().unwrap_or(0);
    let limit = input["limit"].as_u64().unwrap_or(50);
    if limit == 0 || limit > 500 || page > 1_000_000 {
        bail!("Invalid pagination");
    }
    Ok((limit as usize, (page * limit) as usize))
}

pub(crate) fn table_page(input: &Value) -> Value {
    let mut page = input.clone();
    page["page"] = json!(input["page"].as_u64().unwrap_or(1).saturating_sub(1));
    page
}

pub(crate) fn paginate(mut rows: Vec<Value>, input: &Value) -> Result<Vec<Value>> {
    let (limit, offset) = pagination(input)?;
    sort_rows(&mut rows, &input["orderBy"]);
    Ok(rows.into_iter().skip(offset).take(limit).collect())
}

pub(crate) fn sort_rows(rows: &mut [Value], order: &Value) {
    if let Some(column) = order["column"].as_str() {
        let descending = order["order"] == "DESC";
        rows.sort_by(|a, b| {
            let left = &a[column];
            let right = &b[column];
            let order = left
                .as_f64()
                .zip(right.as_f64())
                .map(|(a, b)| a.total_cmp(&b))
                .unwrap_or_else(|| left.as_str().cmp(&right.as_str()));
            if descending { order.reverse() } else { order }
        });
    }
}
