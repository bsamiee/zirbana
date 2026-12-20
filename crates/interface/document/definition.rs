use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeSet, NEVec, NonEmptyIterator};
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::application::App;
use crate::contract::{Fill, Role};
use crate::delivery::{Delivery, GitHub};
use crate::environment::Environment;
use crate::error::{By, Field, Refusal, Rule, Subject, grouped};
use crate::identity::{Id, Kind};
use crate::local::Local;
use crate::measure::Duration;
use crate::names::Name;
use crate::network::Network;
use crate::provider::Form;
use crate::source::{Diagnostic, Index};
use crate::storage::Bucket;
use crate::telemetry::Telemetry;
use crate::wire::decode;
use crate::{application, environment};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
#[display("{}", Self::VERSION)]
pub struct Schema;

impl Schema {
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
}

impl FromStr for Schema {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> { (s == Self::VERSION).then_some(Self).ok_or_else(|| Refusal::Value { rule: Rule::Schema, found: s.to_owned() }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "One backend as its definition printed it, holding what its writer stated and nothing else.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "backend", module: "zirbana", positional: vec!["backend"] })]
pub struct Document {
    #[schemars(description = "Release that printed this document.")]
    #[schemars(with = "String", transform = Role::Fill(Fill::Version))]
    pub schema: Schema,
    #[schemars(description = "Name of the backend, which marks everything made for it.")]
    pub backend: Name,
    #[schemars(description = "Private connectivity shared across machines and CI.")]
    pub network: Option<Network> = None,
    #[schemars(description = "An existing dedicated bucket supporting conditional object writes for remote state. Local state stays on this host.")]
    pub state: Option<Bucket> = None,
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
    pub const fn new(backend: Name) -> Self { Self { schema: Schema, backend, .. } }

    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().filter(|held| held.id.name() == name).at_most_one().ok().flatten() }

    pub fn compile(self) -> Result<Project, DocumentError> {
        let apps = Occurrences::new(self.apps.iter().map(|app| (&app.id, app)));
        let environments = Occurrences::new(self.environments.iter().map(|environment| (&environment.id, environment)));
        match NEVec::try_from_vec(self.violations(&apps, &environments)) {
            Some(refusals) => {
                let source = Index::new(&self);
                let diagnostics = refusals.into_nonempty_iter().map(|refusal| source.locate(None, refusal)).collect();
                Err(DocumentError::Rules { document: Box::new(self), diagnostics })
            }
            None => {
                let indexed_apps = self.apps.iter().enumerate().map(|(slot, app)| (app.id.name().clone(), slot)).collect();
                let indexed_environments = self.environments.iter().enumerate().map(|(slot, environment)| (environment.id.name().clone(), slot)).collect();
                Ok(Project { document: self, apps: indexed_apps, environments: indexed_environments, source: OnceLock::new() })
            }
        }
    }

    fn violations(&self, apps: &Occurrences<'_, Id<{ Kind::App }>, App>, environments: &Occurrences<'_, Id<{ Kind::Environment }>, Environment>) -> Vec<Refusal> {
        let unsupported = self.state.as_ref().is_some_and(|bucket| !bucket.supports_conditional_writes()).then(|| unhonored(Subject::Backend, Field::State, By::Conditional, &Subject::Backend));
        let shared = self.state.iter().flat_map(|state| {
            self.environments
                .iter()
                .filter(|environment| environment.backup.as_ref().is_some_and(|backup| state.same_bucket(backup)))
                .map(|environment| unhonored(Subject::from(&environment.id), Field::Backup, By::Backup, &Subject::Backend))
        });
        let local = environment::kept(&Subject::Local, &self.local.containers, &self.local.daemons);
        let destination = self
            .environments
            .iter()
            .filter(|environment| environment.backup_policy.is_some() && environment.backup.is_none())
            .map(|environment| unhonored(Subject::from(&environment.id), Field::BackupPolicy, By::BackupDestination, &Subject::Backend));
        let postgres = |subject: Subject, settings: &BTreeMap<String, crate::catalog::postgres::Setting>, within: &Subject| {
            let (_, problems) = crate::catalog::postgres::installation::configuration(settings);
            problems.into_iter().map(move |problem| unhonored(subject.clone(), Field::Postgres, By::Postgres(Box::new(problem)), within)).collect::<Vec<_>>()
        };
        let configs = postgres(Subject::Local, &self.local.postgres, &Subject::Local)
            .into_iter()
            .chain(self.environments.iter().flat_map(|environment| {
                let within = Subject::from(&environment.id);
                postgres(within.clone(), &environment.postgres, &within)
            }))
            .chain(self.apps.iter().flat_map(|app| {
                app.needs.iter().flat_map(|(key, request)| match request {
                    crate::service::Request::Postgres(database) =>
                        postgres(Subject::Owner(crate::identity::Owner::App { app: app.id.clone(), key: key.clone() }), &database.settings, &Subject::Backend),
                    _ => Vec::new(),
                })
            }));
        let delivery = self.delivery.iter().flat_map(|Delivery::GitHub(GitHub { production, preview, .. })| core::iter::once(production).chain(preview.as_ref().map(|policy| &policy.environment)));
        let unstated = delivery.filter(|target| matches!(environments.get(target), Lookup::Missing)).map(|target| Refusal::Unresolved {
            subject: Subject::Backend,
            names: Subject::from(target),
            within: Box::new(Subject::Backend),
        });
        local
            .chain(application::broken(&self.apps))
            .chain(application::process_refusals(&self.apps, &self.environments, apps))
            .chain(unsupported)
            .chain(shared)
            .chain(destination)
            .chain(configs)
            .chain(unstated)
            .chain(self.environments.iter().flat_map(|environment| environment.machine_assets.refusals(environment)))
            .chain(environment::broken(self, apps))
            .collect()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> { decode(bytes) }

    pub fn write_json(&self, destination: impl std::io::Write) -> serde_json::Result<()> { serde_json::to_writer(destination, self) }

    #[must_use]
    pub fn schema() -> schemars::Schema { schemars::schema_for!(Self) }
}

#[derive(Debug)]
pub struct Project {
    document: Document,
    apps: BTreeMap<Name, usize>,
    environments: BTreeMap<Name, usize>,
    source: OnceLock<Index>,
}

impl Project {
    pub fn from_json(bytes: &[u8]) -> Result<Self, DocumentError> { Document::decode(bytes)?.compile() }

    #[must_use]
    pub const fn document(&self) -> &Document { &self.document }

    #[must_use]
    pub fn into_document(self) -> Document { self.document }

    #[must_use]
    pub fn app(&self, name: &Name) -> Option<&App> { self.apps.get(name).and_then(|&slot| self.document.apps.get(slot)) }

    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.get(name).and_then(|&slot| self.document.environments.get(slot)) }

    #[must_use]
    pub fn diagnostic(&self, environment: Option<&Environment>, refusal: Refusal) -> Diagnostic { self.source.get_or_init(|| Index::new(&self.document)).locate(environment, refusal) }
}

// --- [REFERENCES] ----------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Lookup<'document, T> {
    Missing,
    Ambiguous,
    Found(&'document T),
}

impl<'document, T> Lookup<'document, T> {
    pub(crate) const fn unique(self) -> Option<&'document T> {
        match self {
            Self::Found(value) => Some(value),
            Self::Missing | Self::Ambiguous => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Occurrences<'document, K, T>(BTreeMap<&'document K, Vec<&'document T>>);

impl<'document, K: Ord, T> Occurrences<'document, K, T> {
    pub(crate) fn new(rows: impl IntoIterator<Item = (&'document K, &'document T)>) -> Self { Self(grouped(rows.into_iter().map(|(key, value)| (key, [value])))) }

    pub(crate) fn get(&self, key: &K) -> Lookup<'document, T> {
        match self.0.get(key).map_or_default(Vec::as_slice) {
            [] => Lookup::Missing,
            [value] => Lookup::Found(*value),
            [_, _, ..] => Lookup::Ambiguous,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn duplicates<T>(ids: impl IntoIterator<Item = T>, by: Subject) -> impl Iterator<Item = Refusal>
where
    T: Ord,
    Subject: From<T>,
{
    let repeated = ids.into_iter().sorted().dedup_with_count().filter(|(count, _)| *count > 1);
    repeated.map(move |(_, id)| Refusal::Duplicate { subject: id.into(), by: NEBTreeSet::new(by.clone()) })
}

pub(crate) fn cycles<T: NodeTrait>(edges: impl IntoIterator<Item = (T, T)>) -> BTreeSet<T> {
    let graph = DiGraphMap::<T, ()>::from_edges(edges);
    tarjan_scc(&graph).into_iter().filter(|group| group.len() > 1 || group.iter().any(|&node| graph.contains_edge(node, node))).flatten().collect()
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

pub(crate) use described;

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("{}", diagnostics.iter().map(|diagnostic| &diagnostic.refusal).format("\n"))]
    Rules { document: Box<Document>, diagnostics: NEVec<Diagnostic> },
}
