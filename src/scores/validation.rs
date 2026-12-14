//! Validate a complete batch before returning any scores to a consumer.
use crate::shared::required;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub(crate) const MAX_RESULT: usize = 131_072;
const MAX_SCORES: usize = 100;

pub(crate) fn validate_scores(object: &Value) -> Result<Value> {
    if serde_json::to_vec(object)?.len() > MAX_RESULT {
        bail!("The evaluator result is too large");
    }
    let output = object["scores"]
        .as_array()
        .filter(|scores| scores.len() <= MAX_SCORES)
        .context("Return an object with an array of at most 100 scores")?;
    Ok(json!({"scores":output.iter().map(score).collect::<Result<Vec<_>>>()?}))
}

fn score(input: &Value) -> Result<Value> {
    let name = required(input, "name")?.trim();
    if name.is_empty() || name.chars().count() > 500 {
        bail!("Every score needs a name");
    }
    let value = &input["value"];
    let data_type = input["dataType"].as_str().unwrap_or_else(|| {
        if value.is_number() {
            "NUMERIC"
        } else {
            "CATEGORICAL"
        }
    });
    let normalized = match data_type {
        "NUMERIC" if value.is_number() => value.clone(),
        "CATEGORICAL" | "TEXT"
            if value
                .as_str()
                .is_some_and(|text| text.len() <= 50000 && !text.is_empty()) =>
        {
            value.clone()
        }
        "BOOLEAN" => {
            let result = value
                .as_bool()
                .or_else(|| match value.as_i64() {
                    Some(0) => Some(false),
                    Some(1) => Some(true),
                    _ => None,
                })
                .or_else(
                    || match value.as_str()?.trim().to_ascii_lowercase().as_str() {
                        "0" | "false" => Some(false),
                        "1" | "true" => Some(true),
                        _ => None,
                    },
                )
                .context("Boolean evaluator scores need a true or false value")?;
            json!(i64::from(result))
        }
        _ => bail!("The score value does not match {data_type}"),
    };
    if (!input["comment"].is_null() && !input["comment"].is_string())
        || (!input["configId"].is_null() && !input["configId"].is_string())
        || (!input["metadata"].is_null() && !input["metadata"].is_object())
    {
        bail!("Invalid score comment, configuration, or metadata");
    }
    Ok(
        json!({"name":name,"value":normalized,"dataType":data_type,"comment":input["comment"],
        "configId":input["configId"],"metadata":input["metadata"]}),
    )
}
