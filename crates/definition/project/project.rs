use core::iter;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::{App, need};
use crate::decoding::decode;
use crate::environment::{Environment, Local};
use crate::errors::{InvalidValue, Refusal, Site, Subject};
use crate::names::Name;
use crate::network::Mesh;
use crate::provider::ExistingBucket;
use crate::provider::github::Delivery;
use crate::quantities::Duration;
use crate::resource::Request;
use crate::resource::postgres::{InvalidSetting, check_settings};
use crate::schema::Annotation;
use crate::service::Form;
use crate::telemetry::Telemetry;
use crate::{app, environment};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display("{}", Self::VERSION)]
pub struct Version;

impl Version {
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
}

impl FromStr for Version {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> { (s == Self::VERSION).then_some(Self).ok_or_else(|| InvalidValue::new(format!("the schema of this engine, `{}`", Self::VERSION), s)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "One backend as its definition printed it, holding what its writer stated and nothing else.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "backend", module: "zirbana", positional: vec!["backend"] })]
pub struct Document {
    #[schemars(description = "Release that printed this document.")]
    #[schemars(with = "String", transform = Annotation::Version)]
    pub schema: Version,
    #[schemars(description = "Name of the backend, which marks everything made for it.")]
    pub backend: Name,
    #[schemars(description = "Private connectivity shared across machines and CI.")]
    pub network: Option<Mesh> = None,
    #[schemars(description = "An existing dedicated bucket supporting conditional object writes for remote state. Local state stays on this host.")]
    pub state: Option<ExistingBucket> = None,
    #[schemars(description = "Default hosted services for environments. Each environment may override a category or slot.")]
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
    #[schemars(description = "How a code host promotes revisions and manages previews for this backend.")]
    pub delivery: Option<Delivery> = None,
    #[schemars(description = "Default OpenTelemetry export destination for application processes.")]
    pub telemetry: Option<Telemetry> = None,
    #[schemars(description = "How long one act of this definition can take, counted from the command's start: when it passes, the run stops \
        waiting on each call and fails naming it.\n\nUnstated, a run ends at its invoker's deadline alone: the `INT` or `TERM` a \
        person, an agent's client, or CI at its job's limit sends.")]
    pub timeout: Option<Duration> = None,
}

impl Document {
    #[must_use]
    pub const fn new(backend: Name) -> Self { Self { schema: Version, backend, .. } }

    #[must_use]
    pub fn app(&self, name: &Name) -> Option<&App> { self.apps.iter().find(|held| held.id.name() == name) }

    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().find(|held| held.id.name() == name) }

    pub fn compile(self) -> Result<Project, DocumentError> {
        match NEVec::try_from_vec(self.check()) {
            Some(refusals) => Err(DocumentError::Rules { document: Box::new(self), refusals }),
            None => Ok(Project(self)),
        }
    }

    fn check(&self) -> Vec<Refusal> {
        let root = Site::from(Subject::Backend);
        let apps = &index(self.apps.iter().map(|app| (&app.id, app)));
        let state = self.state.iter().flat_map(|bucket| {
            let stated = root.key("state");
            let unconditional = (!bucket.supports_conditional_writes()).then(|| stated.clone().refuse("Backblaze B2 lacks the conditional PutObject remote state needs"));
            let shared = self.environments.iter().filter(|environment| environment.backup.as_ref().is_some_and(|backup| bucket.same_bucket(backup)));
            unconditional.into_iter().chain(shared.map(move |environment| Refusal {
                at: Site::from(&environment.id).key("backup"),
                reason: "backups need a bucket apart from the backend's state".to_owned(),
                related: Box::new([stated.clone()]),
            }))
        });
        let databases = self.apps.iter().flat_map(|app| {
            app.needs.iter().filter_map(|(key, request)| match request {
                Request::Postgres(database) => Some((need(app, key).keys(&["postgres", "settings"]), &database.settings)),
                _ => None,
            })
        });
        let servers = self.environments.iter().map(|environment| (Site::from(&environment.id).key("postgres"), &environment.postgres));
        let configured = iter::once((Site::from(Subject::Local).key("postgres"), &self.local.postgres)).chain(servers).chain(databases);
        let settings = configured.flat_map(|(at, settings)| check_settings(settings).map(move |InvalidSetting { name, reason }| at.key(&name).refuse(reason)));
        let undelivered = self
            .delivery
            .iter()
            .flat_map(Delivery::targets)
            .filter(|(target, _)| self.environments.iter().all(|environment| environment.id != **target))
            .map(|(target, path)| path.iter().fold(root.key("delivery"), |at, key| at.key(*key)).refuse(format!("`{target}` is not declared")));
        environment::check_workloads(&Site::from(Subject::Local), &self.local.containers, &self.local.daemons)
            .into_iter()
            .chain(app::check(&self.apps))
            .chain(app::check_processes(&self.apps, &self.environments, apps))
            .chain(state)
            .chain(settings)
            .chain(undelivered)
            .chain(environment::check(self, apps))
            .collect()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { decode(bytes) }

    pub fn write_json(&self, destination: impl std::io::Write) -> serde_json::Result<()> { serde_json::to_writer(destination, self) }

    #[must_use]
    pub fn schema() -> schemars::Schema { schemars::schema_for!(Self) }
}

#[derive(Debug)]
pub struct Project(Document);

impl Project {
    pub fn from_json(bytes: &[u8]) -> Result<Self, DocumentError> { Document::decode(bytes)?.compile() }

    #[must_use]
    pub const fn document(&self) -> &Document { &self.0 }

    #[must_use]
    pub fn into_document(self) -> Document { self.0 }
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("{}", refusals.iter().format("\n"))]
    Rules { document: Box<Document>, refusals: NEVec<Refusal> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn index<'document, K: Ord, T>(rows: impl IntoIterator<Item = (&'document K, &'document T)>) -> BTreeMap<&'document K, Option<&'document T>> {
    rows.into_iter().fold(BTreeMap::new(), |mut held, (key, value)| {
        held.entry(key).and_modify(|repeated| *repeated = None).or_insert(Some(value));
        held
    })
}

pub(crate) fn cycles<T: NodeTrait>(edges: impl IntoIterator<Item = (T, T)>) -> BTreeSet<T> {
    let graph = DiGraphMap::<T, ()>::from_edges(edges);
    tarjan_scc(&graph).into_iter().filter(|group| group.len() > 1 || group.iter().any(|&node| graph.contains_edge(node, node))).flatten().collect()
}
