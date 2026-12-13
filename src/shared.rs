pub(crate) mod query;
pub(crate) mod script;

use anyhow::{Context, Result};
use serde_json::Value;
use std::fmt;

pub(crate) fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .with_context(|| format!("{field} is required"))
}

pub(crate) const LOCAL_ORGANIZATION: &str = "local";

#[derive(Debug)]
pub(crate) struct ProcedureError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl fmt::Display for ProcedureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProcedureError {}

pub(crate) fn fail(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    ProcedureError {
        code,
        message: message.into(),
    }
    .into()
}
