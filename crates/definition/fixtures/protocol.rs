use core::fmt;
use std::collections::BTreeMap;

use jsonrpsee_types::TwoPointZero;
use serde::ser::{Error, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::FailureClass;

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
    Resources(#[serde(serialize_with = "documents")] Vec<zirbana_resources::Request>),
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Isolation {
    Shared,
    Own,
}

#[derive(Serialize)]
pub(crate) struct Action {
    #[serde(flatten)]
    pub(crate) part: Part,
    pub(crate) operation: Operation,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Part {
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

#[derive(Deserialize)]
pub(crate) struct Answer {
    pub(crate) handle: u64,
    pub(crate) values: Values,
}

#[derive(Deserialize)]
pub(crate) struct Values {
    pub(crate) resources: BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) processes: BTreeMap<String, BTreeMap<String, String>>,
    pub(crate) variables: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn documents<S: Serializer>(requests: &[zirbana_resources::Request], serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Resource {
        key: &'static str,
        request: Value,
        local: Option<Value>,
    }

    let resources = requests.iter().map(|&zirbana_resources::Request { key, declaration, local }| {
        let read = |text: &str| text.parse::<Value>().map_err(|error| S::Error::custom(format_args!("the request of `{key}` is no JSON: {error}")));
        Ok(Resource { key, request: read(declaration)?, local: local.map(read).transpose()? })
    });
    resources.collect::<Result<Vec<_>, S::Error>>()?.serialize(serializer)
}
