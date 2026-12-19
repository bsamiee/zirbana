use core::str::FromStr;

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::DeserializeFromStr;

use crate::{App, Bucket, By, DocumentError, Duration, Environment, Field, Fill, Form, Local, Name, Network, Refusal, Role, Rule, Subject, app, environment, read};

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
    #[schemars(description = "How long one act of this definition can take, counted from the command's start: when it passes, the run stops \
        waiting on each call and fails naming it.\n\nUnstated, a run ends at its invoker's deadline alone: the `INT` or `TERM` a \
        person, an agent's client, or CI at its job's limit sends.")]
    pub timeout: Option<Duration> = None,
}

impl Document {
    #[must_use]
    pub fn environment(&self, name: &Name) -> Option<&Environment> { self.environments.iter().find(|held| held.id.name() == name) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn decoded(text: &[u8]) -> Result<Document, DocumentError> {
    let document = read::<Document>(text)?;
    let scope = Subject::Local;
    let local = environment::kept(&scope, &document.local.containers, &document.local.daemons);
    let unsupported = matches!(document.state, Some(Bucket::Backblaze(_))).then(|| unhonored(Subject::Backend, Field::State, By::Conditional, &Subject::Backend));
    let shared = document.state.iter().flat_map(|state| {
        document
            .environments
            .iter()
            .filter(|environment| environment.backup.as_ref().is_some_and(|backup| state.same_bucket(backup)))
            .map(|environment| unhonored(Subject::from(&environment.id), Field::Backup, By::Backup, &Subject::Backend))
    });
    let refusals = local.chain(app::broken(&document.apps)).chain(unsupported).chain(shared).chain(environment::broken(&document)).collect();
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

pub(crate) use described;
