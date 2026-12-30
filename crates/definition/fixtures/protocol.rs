use core::fmt;
use std::collections::BTreeMap;

use jsonrpsee_types::TwoPointZero;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Serialize)]
pub(crate) struct Message {
    pub(crate) jsonrpc: TwoPointZero,
    pub(crate) id: u64,
    #[serde(flatten)]
    pub(crate) request: Request,
}

#[derive(Serialize)]
#[serde(tag = "method", content = "params", rename_all = "lowercase")]
pub(crate) enum Request {
    Acquire {
        #[serde(flatten)]
        subject: Subject,
        instance: Isolation,
    },
    Perform {
        handle: u64,
        action: Action,
    },
    Release {
        handle: u64,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
#[expect(unnameable_types, reason = "closes `Selection`, as restricting a trait needs nightly Rust")]
pub enum Subject {
    App(&'static str),
    Resources(Vec<Entry>),
}

#[derive(Debug, Serialize)]
#[expect(unnameable_types, reason = "part of `Subject`")]
pub struct Entry {
    pub(crate) key: &'static str,
    pub(crate) request: Value,
    pub(crate) local: Option<Value>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
#[expect(unnameable_types, reason = "closes `Instance`, as restricting a trait needs nightly Rust")]
pub enum Isolation {
    Shared,
    Own,
}

#[derive(Serialize)]
pub(crate) struct Action {
    #[serde(flatten)]
    pub(crate) part: Part,
    pub(crate) operation: Operation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    Resource(&'static str),
    Process(&'static str),
}

impl fmt::Display for Part {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resource(key) => write!(formatter, "resource `{key}`"),
            Self::Process(name) => write!(formatter, "process `{name}`"),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Operation {
    Stop,
    Crash,
    Start,
}

// --- [ANSWERS]

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Detail {
    Field(String),
    Failure { class: FailureClass },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum FailureClass {
    Unavailable,
    Retry,
    Refused,
    Forbidden,
    Defect,
}

#[derive(Deserialize)]
pub(crate) struct Answer {
    pub(crate) handle: u64,
    pub(crate) values: Values,
}

#[derive(Deserialize)]
pub(crate) struct Values {
    pub(crate) resources: BTreeMap<String, Properties>,
    pub(crate) processes: BTreeMap<String, Properties>,
    pub(crate) variables: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(transparent)]
pub(crate) struct Properties(BTreeMap<String, String>);

impl Properties {
    pub(crate) fn get(&self, name: &str) -> Option<&String> { self.0.get(name) }
}

impl fmt::Debug for Properties {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_set().entries(self.0.keys()).finish() }
}
