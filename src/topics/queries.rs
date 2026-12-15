//! Read-only topic projections used by the trace table, workspace and public API.
use super::{FACETS, MAPS, facet_versions};
use crate::{
    model::{iso, stable_id},
    resources::string_list,
    shared::{fail, required},
    store::Store,
};
use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn names_by_trace(
    store: &Store,
    project: &str,
    filters: &Value,
) -> Result<BTreeMap<String, Value>> {
    let facets: BTreeSet<_> = filters
        .as_array()
        .into_iter()
        .flatten()
        .filter(|filter| filter["column"] == "topics" && filter["type"] == "categoryOptions")
        .filter_map(|filter| filter["key"].as_str())
        .collect();
    if facets.is_empty() {
        return Ok(BTreeMap::new());
    }
    let definitions = facet_versions(store, project)?;
    let maps = store.resources(project, MAPS)?;
    let mut names = BTreeMap::<String, BTreeMap<String, BTreeSet<String>>>::new();
    for definition in definitions.iter().filter(|row| {
        row["name"]
            .as_str()
            .is_some_and(|name| facets.contains(name))
    }) {
        let id = required(definition, "id")?;
        let name = required(definition, "name")?;
        for map in maps.iter().filter(|map| {
            map["mode"] == "live"
                && map["facetIds"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|facet| facet == id))
        }) {
            let publication = result(store, project, required(map, "id")?, Some(id))?;
            let labels: BTreeMap<_, _> = publication["topics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|topic| Some((topic["stableId"].as_str()?, topic["name"].as_str()?)))
                .collect();
            for row in publication["assignments"].as_array().into_iter().flatten() {
                if let Some((trace, topic)) =
                    row["traceId"].as_str().zip(row["topicStableId"].as_str())
                    && let Some(label) = labels.get(topic)
                {
                    names
                        .entry(trace.to_owned())
                        .or_default()
                        .entry(name.to_owned())
                        .or_default()
                        .insert((*label).to_owned());
                }
            }
        }
    }
    Ok(names
        .into_iter()
        .map(|(id, names)| (id, json!(names)))
        .collect())
}

pub(super) fn get_map(store: &Store, project: &str, id: &str) -> Result<Value> {
    store
        .resource(project, MAPS, id)?
        .ok_or_else(|| fail("NOT_FOUND", "Topic map not found"))
}

pub(super) fn map_filters(map: &Value) -> Value {
    map["filters"]
        .as_array()
        .map(|filters| json!(filters))
        .unwrap_or(json!([]))
}

pub(super) fn rule(map: &Value) -> Value {
    json!({
        "id": map["id"], "projectId": map["projectId"], "name": map["name"], "createdAt": map["createdAt"],
        "updatedAt": map["updatedAt"], "facetIds": map["facetIds"], "filter": map_filters(map),
        "sampling": map["sample"].as_f64().unwrap_or(100.) / 100., "enabled": map["enabled"] != false,
        "lastRefitAt": map["lastRunNs"].as_i64().map(iso),
        "refresh": { "availableAt": null, "running": map["status"] == "Processing" },
    })
}

pub(super) fn stored_map_models(store: &Store, project: &str) -> Result<Value> {
    let maps = store.resources(project, MAPS)?;
    let map = maps
        .iter()
        .find(|map| map["mode"] == "live")
        .or_else(|| maps.first());
    let slot = |name: &str, field: &str| {
        map.and_then(|map| {
            let connection = store.provider(project, map[name].as_str()?).ok()?;
            let default = if field == "embeddingModel" {
                &connection.embedding_model
            } else {
                &connection.model
            };
            let model = map[field]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(default);
            Some(json!({ "provider": connection.name, "model": model }))
        })
    };
    Ok(json!({
        "summary": slot("summaryProvider", "summaryModel"), "embedding": slot("embeddingProvider", "embeddingModel"),
        "clustering": slot("namingProvider", "namingModel"), "embeddingDimensions": map.and_then(|map| map["dimensions"].as_u64()).unwrap_or(1024),
        "enabled": map.map(|map| map["enabled"] != false), "blockedAt": null, "blockReason": null, "blockMessage": null,
        "traceIdleMs": map.and_then(|map| map["readinessSeconds"].as_u64()).map(|seconds| seconds * 1_000),
    }))
}

pub fn result(store: &Store, project: &str, map: &str, facet: Option<&str>) -> Result<Value> {
    let published = store
        .resource(project, "topic-publications", map)?
        .unwrap_or_default();
    let assignments = store.access(|conn| {
        let mut stmt = conn.prepare(
            "SELECT facet,trace,topic,summary,x,y FROM topic_assignments
            WHERE project=?1 AND map=?2 AND (?3 IS NULL OR facet=?3) ORDER BY trace",
        )?;
        Ok(stmt.query_map(params![project,map,facet],|r|Ok(json!({
            "ruleId":map,"facetId":r.get::<_,String>(0)?,"traceId":r.get::<_,String>(1)?,
            "topicStableId":r.get::<_,Option<String>>(2)?,"summary":r.get::<_,Option<String>>(3)?,
            "x":r.get::<_,f64>(4)?,"y":r.get::<_,f64>(5)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut counts = BTreeMap::new();
    for id in assignments
        .iter()
        .filter_map(|row| row["topicStableId"].as_str())
    {
        *counts.entry(id).or_insert(0_usize) += 1;
    }
    let topics: Vec<_> = published["topics"]
        .as_array()
        .into_iter()
        .flatten()
        .cloned()
        .filter_map(|mut item| {
            item["traceCount"] = json!(*counts.get(item["stableId"].as_str()?).unwrap_or(&0));
            (item["traceCount"].as_u64().unwrap_or_default() > 0).then_some(item)
        })
        .collect();
    Ok(json!({"topics":topics,"assignments":assignments,"publishedAt":published["createdAt"]}))
}

pub fn public_data(store: &Store, project: &str, resource: &str) -> Result<Vec<Value>> {
    let live = store
        .resources(project, "topic-maps")?
        .into_iter()
        .filter(|row| row["mode"] == "live")
        .collect::<Vec<_>>();
    if resource == "topic-facets" {
        return Ok(FACETS.iter().map(|(id,name,instruction)| {
            let rules:Vec<_>=live.iter().filter(|rule|string_list(&rule["facetIds"]).iter().any(|facet|facet==id))
                .map(|rule|rule["id"].clone()).collect();
            json!({"id":id,"name":name,"description":instruction,"isBuiltIn":true,
                "active":live.is_empty()||!rules.is_empty(),"ruleIds":rules,"version":1,"prompt":instruction,"publishedMap":null})
        }).collect());
    }
    if resource == "topic-rules" {
        return Ok(live.iter().map(|map|json!({"id":map["id"],"name":map["name"],"filter":map["filters"].as_array().cloned().unwrap_or_default(),
            "sampling":map["sample"].as_f64().unwrap_or(100.0)/100.0,"facetIds":map["facetIds"],"updatedAt":map["updatedAt"]})).collect());
    }
    let facet_name = |id: &str| {
        FACETS
            .iter()
            .find(|(key, _, _)| *key == id)
            .map_or("", |(_, name, _)| *name)
    };
    let mut output = Vec::new();
    let mut seen = BTreeSet::new();
    for map in live {
        let id = map["id"].as_str().unwrap_or_default();
        let data = result(store, project, id, None)?;
        let published = data["publishedAt"].as_str().unwrap_or_default();
        let topic_rows = data["topics"].as_array().cloned().unwrap_or_default();
        if resource == "topics" {
            for mut item in topic_rows {
                let facet = item["facetId"].as_str().unwrap_or_default().to_owned();
                let name = facet_name(&facet);
                item["versionId"] = json!(stable_id(
                    &[item["stableId"].as_str().unwrap_or_default(), published],
                    16
                ));
                item["mapId"] = json!(id);
                item["facetName"] = json!(name);
                item["facet"] = json!({"id":facet,"name":name,"version":1});
                output.push(item);
            }
            continue;
        }
        for item in data["assignments"].as_array().into_iter().flatten() {
            let trace_id = item["traceId"].as_str().unwrap_or_default();
            let facet = item["facetId"].as_str().unwrap_or_default();
            let Some(trace) = store.trace(project, trace_id)? else {
                continue;
            };
            let timestamp = iso(trace.start_ns);
            let name = facet_name(facet);
            if resource == "topic-summaries" {
                if seen.insert((trace_id.to_owned(), facet.to_owned())) {
                    output.push(json!({"traceId":trace_id,"traceName":trace.name,"environment":trace.environment,
                        "timestamp":timestamp,"facetId":facet,"facetName":name,"facetVersion":1,"state":"complete",
                        "summary":item["summary"],"summaryTruncated":false,"createdAt":published}));
                }
            } else {
                let topic=topic_rows.iter().find(|topic|topic["stableId"]==item["topicStableId"]).map(|topic|{
                    json!({"stableId":topic["stableId"],"versionId":stable_id(&[topic["stableId"].as_str().unwrap_or_default(),published],16),
                        "name":topic["name"]})
                });
                output.push(json!({"traceId":trace_id,"timestamp":timestamp,"facetId":facet,"facetName":name,"facetVersion":1,
                    "ruleId":id,"status":if topic.is_some(){"assigned"}else{"outlier"},"topic":topic,"mapId":id,
                    "topicStableId":item["topicStableId"],"createdAt":published}));
            }
        }
    }
    Ok(output)
}
