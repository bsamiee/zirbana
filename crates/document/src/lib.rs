#![feature(default_field_values, deref_patterns, iterator_try_collect)]

use core::str::FromStr;
use std::collections::BTreeMap;

use itertools::Itertools as _;
use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_path_to_error::Error;
use serde_with::DeserializeFromStr;
use zirbana_types::{Fill, Name, Refusal, Role, Rule, Subject, Vendor, read};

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
    pub forms: Vec<Vendor> = Vec::new(),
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
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().find(|held| held.id.name == *name) }

    #[must_use]
    pub fn bucketed(&self) -> bool { self.forms.contains(&Vendor::Cloudflare) && self.environments.iter().any(|held| !held.machines.is_empty()) }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] Error<serde_json::Error>),
    #[error("{}", _0.iter().format("\n"))]
    Rules(NEVec<Refusal>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn decoded(text: &[u8]) -> Result<Document, DocumentError> {
    let document = read::<Document>(text)?;
    let local = environment::kept(&Subject::Local, &document.local.containers, &document.local.daemons);
    let vendors = slots::broken(document.network, &document.forms, &document.environments);
    let refusals = local.chain(app::broken(&document.apps)).chain(vendors).chain(environment::broken(&document)).collect();
    NEVec::try_from_vec(refusals).map(DocumentError::Rules).map_or(Ok(document), Err)
}

pub(crate) fn duplicates<T>(ids: impl IntoIterator<Item = T>, by: Subject) -> impl Iterator<Item = Refusal>
where
    T: Ord,
    Subject: From<T>,
{
    let stated = ids.into_iter().fold(BTreeMap::<T, bool>::new(), |mut seen, id| {
        seen.entry(id).and_modify(|again| *again = true).or_default();
        seen
    });
    stated.into_iter().filter_map(move |(id, again)| again.then(|| Refusal::Duplicate { subject: id.into(), by: NEBTreeSet::new(by.clone()) }))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod app;
mod environment;
mod local;
mod slots;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app::{App, Identity, Image, Named, Objects, Process, Queue, ROOT_KEY, Receive, Request, Setting, Source, Steady, Stream, fixture, folder, given, machine_key, processes, shared, variable};
pub use environment::{Environment, Instance, Machine, Move, On, Place, Route, Scheduling, Serve, Set, Ssh, Target, answered};
pub use local::{Binary, CommandLine, Container, ContainerLogs, Daemon, Docker, DockerStart, Limits, Local, Logs, Program, UserName, WorkingDirectory};
pub use slots::{Bucket, Capacity, Member, Network, Zone};
