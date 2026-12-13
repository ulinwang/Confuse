//! Evaluation policy and execution shared by desktop tests, rules and backfills.

pub(crate) mod access;
pub(crate) mod catalog;
mod code;
pub(crate) mod judge;
pub(crate) mod legacy;
pub(crate) mod legacy_poll;
mod registry;
pub(crate) mod rules;
pub(crate) mod runs;
pub(crate) mod worker;

const INTERNAL_SOURCE: &str = "Evaluator";
