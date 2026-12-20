use core::str::FromStr;
use std::collections::BTreeSet;

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::DeserializeFromStr;

use crate::{application, environment};
use crate::application::App;
use crate::contract::{Fill, Role};
use crate::delivery::{Delivery, GitHubDelivery};
use crate::environment::Environment;
use crate::error::{By, DocumentError, Field, Refusal, Rule, Subject};
use crate::local::Local;
use crate::measure::Duration;
use crate::names::Name;
use crate::network::Network;
use crate::provider::Form;
use crate::storage::Bucket;
use crate::telemetry::Telemetry;
use crate::wire::read;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, DeserializeFromStr)]
pub struct Schema;

impl Schema {
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
}

impl FromStr for Schema {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> { (s == Self::VERSION).then_some(Self).ok_or_else(|| Refusal::Value { rule: Rule::Schema, found: s.to_owned() }) }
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
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().find(|held| held.id.name() == name) }

    pub fn analyze(&self) -> impl Iterator<Item = Refusal> {
        let unsupported = matches!(self.state, Some(Bucket::Backblaze(_))).then(|| unhonored(Subject::Backend, Field::State, By::Conditional, &Subject::Backend));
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
        let delivery =
            self.delivery.iter().flat_map(|Delivery::GitHub(GitHubDelivery { production, preview, .. })| core::iter::once(production).chain(preview.as_ref().map(|policy| &policy.environment)));
        let unstated = delivery.filter(|target| self.environment(target.name()).is_none()).map(|target| Refusal::Unresolved {
            subject: Subject::Backend,
            names: Subject::from(target),
            within: Box::new(Subject::Backend),
        });
        local
            .chain(application::broken(&self.apps))
            .chain(application::process_refusals(&self.apps, &self.environments))
            .chain(unsupported)
            .chain(shared)
            .chain(destination)
            .chain(unstated)
            .chain(self.environments.iter().flat_map(|environment| environment.machine_assets.refusals(environment)))
            .chain(environment::broken(self))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> {
        read(bytes)
    }

    pub fn schema() -> schemars::Schema { schemars::schema_for!(Self) }

    pub fn validated(bytes: &[u8]) -> Result<Self, DocumentError> {
        let document = Self::decode(bytes)?;
        match NEVec::try_from_vec(document.analyze().collect()) {
            Some(refusals) => Err(DocumentError::Rules { document: Box::new(document), refusals }),
            None => Ok(document),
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
