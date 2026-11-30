use super::{
    batch_actions::JOBS,
    fail,
    tracing::{event_rows, observation, sort_rows},
};
use crate::{
    desktop::required,
    model::{Observation, iso, now_ns, stable_id},
    store::Store,
};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use serde_json_path::JsonPath;

pub(super) const ADD_OBSERVATIONS: &str = "observation-add-to-dataset";
const MAX_SELECTION: usize = 1_000;
const TARGET_FIELDS: [(&str, Source); 3] = [
    ("input", Source::Input),
    ("expectedOutput", Source::Output),
    ("metadata", Source::Metadata),
];

#[derive(Clone, Copy)]
enum Source {
    Input,
    Output,
    Metadata,
}

impl Source {
    fn parse(field: &str) -> Result<Self> {
        match field {
            "input" => Ok(Self::Input),
            "output" => Ok(Self::Output),
            "metadata" => Ok(Self::Metadata),
            _ => bail!("Choose input, output, or metadata"),
        }
    }

    fn read(self, observation: &Observation) -> &Value {
        match self {
            Self::Input => &observation.input,
            Self::Output => &observation.output,
            Self::Metadata => &observation.metadata,
        }
    }
}

struct Selector {
    source: Source,
    path: JsonPath,
    expression: String,
}

impl Selector {
    fn new(field: &str, path: &str) -> Result<Self> {
        let path = path.trim();
        if path.len() > 4096 {
            bail!("JSONPath is too long");
        }
        Ok(Self {
            source: Source::parse(field)?,
            path: JsonPath::parse(path).context("Invalid JSONPath")?,
            expression: path.to_owned(),
        })
    }

    fn apply(&self, observation: &Observation) -> Result<Value> {
        let source = self.source.read(observation);
        let parsed = source
            .as_str()
            .and_then(|value| serde_json::from_str(value).ok());
        let nodes = self.path.query(parsed.as_ref().unwrap_or(source)).all();
        match nodes.as_slice() {
            [] => bail!("JSONPath {} did not match any data", self.expression),
            [value] => Ok((*value).clone()),
            _ => Ok(json!(nodes)),
        }
    }
}

enum Entry {
    Static(String),
    Selected(Selector),
}

enum Field {
    Entire(Source),
    Empty,
    Query(Selector),
    Object(Vec<(Vec<String>, Entry)>),
}

impl Field {
    fn parse(input: &Value, source: Source) -> Result<Self> {
        let config = &input["custom"];
        match required(input, "mode")? {
            "full" => Ok(Self::Entire(source)),
            "none" => Ok(Self::Empty),
            "custom" if config.is_null() => Ok(Self::Entire(source)),
            "custom" => match required(config, "type")? {
                "root" => {
                    let root = &config["rootConfig"];
                    if root.is_null() {
                        return Ok(Self::Entire(source));
                    }
                    Ok(Self::Query(Selector::new(
                        required(root, "sourceField")?,
                        required(root, "jsonPath")?,
                    )?))
                }
                "keyValueMap" => {
                    let mut entries = Vec::new();
                    for entry in config["keyValueMapConfig"]["entries"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        let key = required(entry, "key")?;
                        let value = entry["value"]
                            .as_str()
                            .context("A mapping value is required")?;
                        let path = key.split('.').map(str::to_owned).collect::<Vec<_>>();
                        if path.len() > 128 || path.iter().any(String::is_empty) {
                            bail!("Invalid destination key");
                        }
                        let entry = if value.starts_with('$') {
                            Entry::Selected(Selector::new(required(entry, "sourceField")?, value)?)
                        } else {
                            Entry::Static(value.to_owned())
                        };
                        entries.push((path, entry));
                    }
                    if entries.is_empty() {
                        Ok(Self::Entire(source))
                    } else {
                        Ok(Self::Object(entries))
                    }
                }
                _ => bail!("Invalid custom mapping"),
            },
            _ => bail!("Invalid dataset field mapping"),
        }
    }

    fn apply(&self, observation: &Observation) -> Result<Value> {
        match self {
            Self::Entire(source) => Ok(source.read(observation).clone()),
            Self::Empty => Ok(Value::Null),
            Self::Query(selector) => selector.apply(observation),
            Self::Object(entries) => {
                let mut data = Value::Object(Map::new());
                for (path, entry) in entries {
                    let value = match entry {
                        Entry::Static(value) => json!(value),
                        Entry::Selected(selector) => selector.apply(observation)?,
                    };
                    let mut target = &mut data;
                    for key in path {
                        if !target.is_object() {
                            *target = Value::Object(Map::new());
                        }
                        target = &mut target[key.as_str()];
                    }
                    *target = value;
                }
                Ok(data)
            }
        }
    }
}

fn mapping(config: &Value) -> Result<Vec<(&'static str, Field)>> {
    TARGET_FIELDS
        .into_iter()
        .map(|(name, source)| Ok((name, Field::parse(&config["mapping"][name], source)?)))
        .collect()
}

pub(super) fn queue(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let config = &input["config"];
    let dataset = required(config, "datasetId")?;
    store
        .resource(project, "datasets", dataset)?
        .filter(|row| row["id"] == dataset)
        .ok_or_else(|| fail("NOT_FOUND", "Dataset not found"))?;
    mapping(config)?;
    let query = &input["query"];
    let mut rows = event_rows(store, project, query)?;
    if rows.len() > MAX_SELECTION {
        bail!("Choose at most 1,000 observations before adding them to a dataset");
    }
    sort_rows(&mut rows, &query["orderBy"]);
    let targets = rows
        .into_iter()
        .map(|row| json!({"traceId":row["traceId"],"id":row["id"]}))
        .collect::<Vec<_>>();
    let total = targets.len();
    let table = if query["useEventsTable"] == false {
        "observations"
    } else {
        "events"
    };
    let row = store.put_resource(
        project,
        JOBS,
        json!({
            "actionType":ADD_OBSERVATIONS,"tableName":table,"status":"QUEUED",
            "config":config,"query":query,"targets":targets,"totalCount":total,
            "processedCount":0,"failedCount":0,"finishedAt":null,"log":null,
        }),
    )?;
    Ok(json!({"id":row["id"]}))
}

fn prepare(
    store: &Store,
    project: &str,
    id: &str,
    dataset: &str,
    target: &Value,
    fields: &[(&str, Field)],
) -> Result<Value> {
    let trace = required(target, "traceId")?;
    let span = required(target, "id")?;
    let observation =
        observation(store, project, trace, span)?.context("Observation was removed")?;
    let mut item = json!({
        "id":stable_id(&[project,id,trace,span],16),
        "datasetId":dataset,"sourceTraceId":trace,"sourceObservationId":span,"status":"ACTIVE"
    });
    for (name, field) in fields {
        item[*name] = field.apply(&observation)?;
    }
    Ok(item)
}

fn step(store: &Store, project: &str, row: &Value) -> Result<()> {
    let id = required(row, "id")?;
    let dataset = required(&row["config"], "datasetId")?;
    let fields = mapping(&row["config"])?;
    let targets = row["targets"]
        .as_array()
        .context("Batch selection is missing")?;
    let mut processed = row["processedCount"].as_u64().unwrap_or_default();
    let mut failed = row["failedCount"].as_u64().unwrap_or_default();
    let mut log = row["log"].as_str().map(str::to_owned);
    let current = targets
        .iter()
        .skip((processed + failed) as usize)
        .take(25)
        .map(|target| prepare(store, project, id, dataset, target, &fields))
        .collect::<Vec<_>>();
    store.transaction(|tx| {
        for item in current {
            let result = item.and_then(|item| Store::write_resource(tx,project,"dataset-items",item));
            match result {
                Ok(_) => processed += 1,
                Err(error) if error.is::<rusqlite::Error>() => return Err(error),
                Err(error) => {
                    failed += 1;
                    log.get_or_insert_with(|| error.to_string());
                },
            }
        }
        let done = processed + failed >= targets.len() as u64;
        let status = if !done { "PROCESSING" } else if failed == 0 { "COMPLETED" }
            else if processed == 0 { "FAILED" } else { "PARTIAL" };
        Store::write_resource(tx,project,JOBS,json!({"id":id,"status":status,
            "processedCount":processed,"failedCount":failed,"log":log,"finishedAt":done.then(||iso(now_ns()))}))?;
        if done {
            Store::write_notification(tx,project,"Add to dataset",&format!("{processed} added · {failed} failed"),
                if failed == 0 { "success" } else { "warning" },None,true)?;
        }
        Ok(())
    })
}

pub(super) fn process_pending(store: &Store, project: &str) -> Result<()> {
    for row in store.resources(project, JOBS)?.into_iter().filter(|row| {
        row["actionType"] == ADD_OBSERVATIONS
            && matches!(row["status"].as_str(), Some("QUEUED" | "PROCESSING"))
    }) {
        step(store, project, &row)?;
    }
    Ok(())
}
