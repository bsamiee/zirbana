#![feature(default_field_values, deref_patterns, iterator_try_collect)]

use core::str::FromStr;

use itertools::Itertools as _;
use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_path_to_error::Error;
use serde_with::DeserializeFromStr;
use zirbana_types::{By, Field, Fill, Form, Name, Refusal, Role, Rule, Subject, read};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, DeserializeFromStr)]
pub struct Schema;

impl FromStr for Schema {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> { (s == env!("CARGO_PKG_VERSION")).then_some(Self).ok_or_else(|| Refusal::Value { rule: Rule::Schema, found: s.to_owned() }) }
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "One backend as its definition printed it, holding what its writer stated and nothing else.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "backend", module: "zirbana", positional: vec!["backend"] })]
pub struct Document {
    #[schemars(description = "Release that printed this document.")]
    #[schemars(with = "String", transform = Role::Fill(Fill::Version))]
    pub schema: Schema,
    #[schemars(description = "Name of the backend, which marks everything made for it.")]
    pub backend: Name,
    #[schemars(description = "The private network every machine and CI join, which a backend with machines states with its first machine.")]
    pub network: Option<Network> = None,
    #[schemars(description = "Form values, one per category or slot at most, each serving every environment with machines whose own `forms` states \
        no other.\n\nIts object storage form holds stored state and each environment's first backup target, so a backend with machines states one.")]
    #[serde(default)]
    pub forms: Vec<Form> = Vec::new(),
    #[schemars(description = "This computer, an environment every backend has whether or not it is stated.")]
    #[serde(default)]
    pub local: Local = Local { .. },
    #[schemars(description = "Apps of the backend, each of which every environment runs unless it narrows its apps.")]
    #[serde(default)]
    pub apps: Vec<App> = Vec::new(),
    #[schemars(description = "Environments of the backend beside `local`.")]
    #[serde(default)]
    pub environments: Vec<Environment> = Vec::new(),
}

impl Document {
    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().find(|held| held.id.name() == name) }

    #[must_use]
    pub fn bucketed(&self) -> bool { slots::stored(&self.forms) && self.environments.iter().any(|held| !held.machines.is_empty()) }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] Error<serde_json::Error>),
    #[error("{}", refusals.iter().format("\n"))]
    Rules { document: Box<Document>, refusals: NEVec<Refusal> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn decoded(text: &[u8]) -> Result<Document, DocumentError> {
    let document = read::<Document>(text)?;
    let scope = Subject::Local;
    let local = environment::kept(&scope, &document.local.containers, &document.local.daemons);
    let vendors = slots::broken(document.network, &document.forms, &document.environments);
    let refusals = local.chain(app::broken(&document.apps)).chain(vendors).chain(environment::broken(&document)).collect();
    match NEVec::try_from_vec(refusals) {
        Some(refusals) => Err(DocumentError::Rules { document: Box::new(document), refusals }),
        None => Ok(document),
    }
}

pub(crate) fn duplicates<T>(ids: impl IntoIterator<Item = T>, by: Subject) -> impl Iterator<Item = Refusal>
where
    T: Ord,
    Subject: From<T>,
{
    let repeated = ids.into_iter().sorted().dedup_with_count().filter(|(count, _)| *count > 1);
    repeated.map(move |(_, id)| Refusal::Duplicate { subject: id.into(), by: NEBTreeSet::new(by.clone()) })
}

pub(crate) fn unhonored(subject: Subject, field: Field, by: By, within: &Subject) -> Refusal {
    let scope = Box::new(within.clone());
    Refusal::Unhonored { subject: Box::new(subject), field, by, within: scope }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! described {
    ($($text:ident => $description:literal),+ $(,)?) => {$(
        impl schemars::JsonSchema for $text {
            fn schema_name() -> std::borrow::Cow<'static, str> { stringify!($text).into() }

            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema { schemars::json_schema!({ "description": $description, "type": "string" }) }
        }
    )+};
}

mod app;
mod environment;
mod local;
mod request;
mod slots;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app::{App, Image, Need, Process, ROOT_KEY, Setting, Source, Steady, folder, given, machine_key, processes, variable};
pub use environment::{Environment, Instance, Machine, Move, On, Place, Route, Scheduling, Serve, Set, Ssh, Target, Weekday, Window, answered};
pub use local::{Absolute, Bare, Binary, CommandLine, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Program, UserName, WorkingDirectory};
pub use request::{BucketOption, Identity, Named, Objects, Queue, Receive, Redirect, Request, Stream, holds, shared};
pub use slots::{Bucket, Capacity, Member, Network, Zone};
