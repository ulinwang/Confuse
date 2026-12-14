use crate::{
    evaluation::runs,
    shared::query::{includes, paginate, sort_rows},
    shared::{fail, required},
    store::Store,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const RULES: &str = "evaluation-rules";
const EVALUATORS: &str = "evaluators";
const VERSIONS: &str = "evaluator-versions";

fn execution_status(run: &Value) -> &'static str {
    if run["status"] == "RUNNING" {
        "PENDING"
    } else if run["success"] == true {
        "COMPLETED"
    } else {
        "ERROR"
    }
}

fn legacy_template(project: &str, evaluator: &Value, version: &Value) -> Value {
    let code = matches!(evaluator["type"].as_str(), Some("CODE" | "code"));
    let mut template = if version.is_object() {
        version.clone()
    } else {
        json!({"id":evaluator["id"],"version":1,"vars":[],
            "prompt":evaluator["prompt"],"sourceCode":evaluator["code"],
            "sourceCodeLanguage":code.then_some("TYPESCRIPT"),"model":evaluator["model"],
            "provider":evaluator["provider"],"modelParams":evaluator["modelParams"],
            "outputDefinition":evaluator["outputDefinition"],"createdAt":evaluator["createdAt"]})
    };
    template["evaluatorId"] = evaluator["id"].clone();
    template["name"] = evaluator["name"].clone();
    template["type"] = json!(if code { "CODE" } else { "LLM_AS_JUDGE" });
    template["projectId"] = json!(project);
    template["updatedAt"] = evaluator["updatedAt"].clone();
    template
}

struct History {
    latest: BTreeMap<String, Value>,
    versions: Vec<Value>,
    rules: Vec<Value>,
}

impl History {
    fn read(store: &Store, project: &str) -> Result<Self> {
        let owners = store
            .resources(project, EVALUATORS)?
            .into_iter()
            .filter(|row| {
                row["type"] != "PLUGIN"
                    && row["type"] != "FACET"
                    && row["type"] != "DECISION_MODEL"
                    && row["deletedAt"].is_null()
            })
            .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row)))
            .collect::<BTreeMap<_, _>>();
        let latest = owners
            .iter()
            .map(|(id, owner)| {
                (
                    id.clone(),
                    legacy_template(project, owner, &owner["latestVersion"]),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let mut versions = store
            .resources(project, VERSIONS)?
            .into_iter()
            .filter_map(|version| {
                let owner = owners.get(version["evaluatorId"].as_str()?)?;
                Some(legacy_template(project, owner, &version))
            })
            .collect::<Vec<_>>();
        versions.extend(
            owners
                .iter()
                .filter(|(_, owner)| !owner["latestVersion"].is_object())
                .filter_map(|(id, _)| latest.get(id).cloned()),
        );
        let rules = store.resources(project, RULES)?;
        Ok(Self {
            latest,
            versions,
            rules,
        })
    }

    fn config(&self, rule: &Value) -> Option<Value> {
        let assignment = rule["assignments"].as_array().and_then(|list| list.first());
        let evaluator = assignment
            .and_then(|entry| entry["evaluatorId"].as_str())
            .or(rule["evaluator"].as_str());
        let template = evaluator.and_then(|id| self.latest.get(id));
        let target = rule["targetObject"]
            .as_str()
            .unwrap_or(if rule["datasetId"].is_string() {
                "dataset"
            } else {
                "trace"
            });
        if !matches!(target, "trace" | "dataset" | "event" | "experiment") {
            return None;
        }
        let active = rule["status"].as_str().map_or(
            rule["active"] != false && rule["enabled"] != false,
            |status| status == "ACTIVE",
        );
        let status = if active { "ACTIVE" } else { "INACTIVE" };
        let time_scope = rule["timeScope"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![json!("NEW")]);
        Some(json!({
            "id":rule["id"],"projectId":rule["projectId"],"targetObject":target,"status":status,
            "evalTemplateId":template.and_then(|row| row["id"].as_str()).unwrap_or_default(),
            "evalTemplate":template,"scoreName":rule["scoreName"].as_str()
                .or_else(|| template?.get("name")?.as_str()).or(rule["name"].as_str()).unwrap_or("Evaluator"),
            "filter":rule["filter"].as_array().cloned().unwrap_or_default(),
            "sampling":rule["sampling"].as_f64().unwrap_or(1.0),
            "delay":rule["delay"].as_f64().unwrap_or(10_000.0),
            "variableMapping":assignment.and_then(|entry|entry["variableMapping"].as_array())
                .or_else(|| template?["variableMapping"].as_array()).or_else(||rule["variableMapping"].as_array())
                .cloned().unwrap_or_default(),
            "displayStatus":status,"jobType":"EVAL","timeScope":time_scope,
            "createdAt":rule["createdAt"],"updatedAt":rule["updatedAt"],
            "blockedAt":rule["blockedAt"],"blockReason":rule["blockReason"],"blockMessage":rule["blockMessage"],
        }))
    }

    fn by_version(&self, id: &str) -> Option<&Value> {
        self.versions.iter().find(|row| row["id"] == id)
    }

    fn usage(&self, evaluator: &Value) -> Vec<Value> {
        self.rules
            .iter()
            .filter(|rule| {
                rule["evaluator"] == *evaluator
                    || rule["assignments"].as_array().is_some_and(|list| {
                        list.iter().any(|entry| entry["evaluatorId"] == *evaluator)
                    })
            })
            .filter_map(|rule| self.config(rule))
            .collect()
    }
}

pub(super) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let history = History::read(store, project)?;
    let configs = || history.rules.iter().filter_map(|rule| history.config(rule));
    let search = input["searchQuery"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let matches = |value: &Value| {
        value
            .as_str()
            .is_some_and(|value| value.to_lowercase().contains(&search))
    };
    let result = match name {
        "evals.counts" => {
            let rules = configs().collect::<Vec<_>>();
            json!({"configCount":rules.len(),"configActiveCount":rules.iter().filter(|row|row["status"]=="ACTIVE").count(),
                "templateCount":history.latest.len(),
                "legacyConfigCount":rules.iter().filter(|row|matches!(row["targetObject"].as_str(),Some("trace"|"dataset"))).count()})
        }
        "evals.allConfigs" => {
            let configs = configs()
                .filter(|row| matches(&row["scoreName"]) && includes(row, &input["filter"]))
                .collect::<Vec<_>>();
            let total = configs.len();
            json!({"configs":paginate(configs,input)?,"totalCount":total})
        }
        "evals.configById" => {
            let id = required(input, "id")?;
            configs().find(|row| row["id"] == id).unwrap_or_default()
        }
        "evals.templateById" => history
            .by_version(required(input, "id")?)
            .cloned()
            .unwrap_or_default(),
        "evals.templateNames" => {
            let mut templates = history.latest.values().filter(|row|matches(&row["name"])).map(|row| {
                json!({"latestId":row["id"],"name":row["name"],"projectId":row["projectId"],"version":row["version"],
                    "latestCreatedAt":row["createdAt"],"usageCount":history.usage(&row["evaluatorId"]).len(),
                    "partner":row["partner"],"provider":row["provider"],"model":row["model"],"type":row["type"],
                    "sourceCodeLanguage":row["sourceCodeLanguage"],"outputDefinition":row["outputDefinition"]})
            }).collect::<Vec<_>>();
            sort_rows(&mut templates, &json!({"column":"name","order":"ASC"}));
            let total = templates.len();
            json!({"templates":paginate(templates,input)?,"totalCount":total})
        }
        "evals.allTemplates" | "evals.latestTemplates" => {
            let mut templates = if let Some(id) = input["id"].as_str() {
                history.by_version(id).cloned().into_iter().collect()
            } else {
                history.latest.values().cloned().collect::<Vec<_>>()
            };
            sort_rows(&mut templates, &json!({"column":"name","order":"ASC"}));
            let total = templates.len();
            if input["limit"].is_number() {
                templates = paginate(templates, input)?;
            }
            json!({"templates":templates,"totalCount":total})
        }
        "evals.allTemplatesForName" => {
            let name = required(input, "name")?;
            let mut templates = history
                .versions
                .into_iter()
                .filter(|row| row["name"] == name)
                .collect::<Vec<_>>();
            templates.sort_by_key(|row| std::cmp::Reverse(row["version"].as_u64()));
            json!({"templates":templates})
        }
        "evals.jobConfigsByTarget" => {
            let target = &input["targetObject"];
            json!(
                configs()
                    .filter(|row| {
                        target
                            .as_array()
                            .map_or(*target == row["targetObject"], |values| {
                                values.contains(&row["targetObject"])
                            })
                    })
                    .collect::<Vec<_>>()
            )
        }
        "evals.evaluatorsByTemplateName" | "evals.jobConfigsByTemplateName" => {
            let name = required(input, "evalTemplateName")?;
            json!({"evaluators": configs().filter(|row|row["evalTemplate"]["name"]==name).collect::<Vec<_>>()})
        }
        "evals.evalTemplateUsage" => {
            let version = history.by_version(required(input, "evalTemplateId")?);
            json!(version.map_or_else(Vec::new, |version| history.usage(&version["evaluatorId"])))
        }
        "evals.jobConfigsByDatasetId" => {
            let dataset = required(input, "datasetId")?;
            json!(
                configs()
                    .filter(|row| row["targetObject"] == "dataset"
                        && row["status"] == "ACTIVE"
                        && includes(&json!({"datasetId":dataset}), &row["filter"]))
                    .map(|row| json!({"id":row["id"],"scoreName":row["scoreName"]}))
                    .collect::<Vec<_>>()
            )
        }
        "evals.costByEvaluatorIds" => {
            runs::costs(store, project, &input["evaluatorIds"], "ruleId")?
        }
        "evals.getLogs" => {
            let scope = input["jobConfigurationId"].as_str();
            let rules = configs().map(|row| row["id"].clone()).collect::<Vec<_>>();
            let scores = store
                .scores(project, None, None, i64::MAX as usize, 0)?
                .0
                .into_iter()
                .filter_map(|score| {
                    Some((
                        score["metadata"]["executionTraceId"].as_str()?.to_owned(),
                        score,
                    ))
                })
                .collect::<BTreeMap<_, _>>();
            let logs = store.resources(project,"evaluation-runs")?.into_iter().filter(|run| {
                rules.contains(&run["ruleId"]) && scope.is_none_or(|id| run["ruleId"] == id)
            }).map(|run| {
                let score = run["executionTraceId"].as_str().and_then(|id|scores.get(id));
                json!({"id":run["id"],"jobConfigurationId":run["ruleId"],
                "status":execution_status(&run),
                "startTime":run["createdAt"],"endTime":run["updatedAt"],"createdAt":run["createdAt"],
                "executionTraceId":run["executionTraceId"],"error":run["error"],"updatedAt":run["updatedAt"],
                "jobInputTraceId":run["targetTraceId"].as_str().or_else(|| score?["traceId"].as_str()),
                "jobOutputScoreId":score.map(|row|&row["id"]),"score":score,
                "jobTemplateId":run["evaluatorVersionId"].as_str().or_else(|| {
                    history.latest.get(run["evaluatorId"].as_str()?)?["id"].as_str()
                })})
            })
                .filter(|row|includes(row,&input["filter"])).collect::<Vec<_>>();
            let total = logs.len();
            json!({"data":paginate(logs,input)?,"totalCount":total})
        }
        "evals.jobExecutionCountsByEvaluatorIds" => {
            let mut groups = input["evaluatorIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| {
                    id.as_str()
                        .map(|id| (id.to_owned(), BTreeMap::<&str, usize>::new()))
                })
                .collect::<BTreeMap<_, _>>();
            for run in store.resources(project, "evaluation-runs")? {
                if let Some(id) = run["ruleId"].as_str()
                    && let Some(group) = groups.get_mut(id)
                {
                    let state = execution_status(&run);
                    *group.entry(state).or_default() += 1;
                }
            }
            json!(
                groups
                    .into_iter()
                    .map(|(id, states)| (
                        id,
                        states
                            .into_iter()
                            .map(|(status, count)| json!({"status":status,"count":count}))
                            .collect::<Vec<_>>()
                    ))
                    .collect::<BTreeMap<_, _>>()
            )
        }
        "evals.avgCostByEvaluatorIds" => {
            let mut groups = BTreeMap::<String, (f64, usize)>::new();
            for run in store.resources(project, "evaluation-runs")? {
                if let Some(id) = run["ruleId"].as_str()
                    && input["evaluatorIds"]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&run["ruleId"]))
                    && let Some(cost) = run["estimatedCostUsd"].as_f64()
                {
                    let (total, count) = groups.entry(id.to_owned()).or_default();
                    *total += cost;
                    *count += 1;
                }
            }
            json!(
                groups
                    .into_iter()
                    .map(|(id, (cost, count))| (
                        id,
                        json!({"avgCost":cost/count as f64,
                "executionCount":count})
                    ))
                    .collect::<BTreeMap<_, _>>()
            )
        }
        _ => {
            return Err(fail(
                "NOT_IMPLEMENTED",
                format!("Workspace procedure is unavailable: {name}"),
            ));
        }
    };
    Ok(result)
}
