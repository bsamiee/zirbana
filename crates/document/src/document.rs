use core::fmt;
use core::str::FromStr;
use std::collections::BTreeSet;

use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_path_to_error::Error;
use serde_with::{DeserializeFromStr, serde_as};
use zirbana_types::{Form, Name, Object, Refusal, Rule, Subject, Word, read};

use crate::{App, Environment, Local, Network, app, environment, slots};

#[derive(Debug, PartialEq, Eq, DeserializeFromStr)]
pub struct Schema;

impl FromStr for Schema {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> { (s == env!("CARGO_PKG_VERSION")).then_some(Self).ok_or_else(|| Refusal::Value { rule: Rule::Schema, found: s.to_owned() }) }
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "One backend as its definition printed it, holding what its writer stated and nothing else.")]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "backend", "module": "zirbana", "positional": ["backend"] } }))]
pub struct Document {
    #[schemars(description = "Release that printed this document.")]
    #[schemars(with = "String", extend("x-zirbana" = { "fill": "version" }))]
    pub schema: Schema,
    #[schemars(description = "Name of the backend, which marks everything made for it.")]
    #[schemars(with = "String")]
    pub backend: Name,
    #[schemars(description = "The private network every machine and CI join, which a backend with machines states with its first machine (decision \
        621).")]
    #[serde_as(deserialize_as = "Option<Word<Network>>")]
    #[serde(default)]
    pub network: Option<Network> = None,
    #[schemars(description = "Each category's form, and each slot's, in every environment with machines, where an environment's own `forms` states \
        one that differs:\nits object storage form holds stored state and each environment's first backup target, and a backend with machines \
        states one (decision 620).")]
    #[serde_as(deserialize_as = "Vec<Word<Form>>")]
    #[serde(default)]
    pub forms: Vec<Form> = Vec::new(),
    #[schemars(description = "This computer, an environment every backend has whether or not it is stated.")]
    #[serde_as(deserialize_as = "Option<Object<Local>>")]
    #[serde(default)]
    pub local: Option<Local> = None,
    #[schemars(description = "Apps of the backend, each of which every environment runs unless it narrows its apps.")]
    #[serde_as(deserialize_as = "Vec<Object<App>>")]
    #[serde(default)]
    pub apps: Vec<App> = Vec::new(),
    #[schemars(description = "Environments of the backend beside `local`.")]
    #[serde_as(deserialize_as = "Vec<Object<Environment>>")]
    #[serde(default)]
    pub environments: Vec<Environment> = Vec::new(),
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] Error<serde_json::Error>),
    #[error("{}", fmt::from_fn(|formatter| {
        let (first, rest) = _0.split_first();
        write!(formatter, "{first}")?;
        rest.iter().try_for_each(|refusal| write!(formatter, "\n{refusal}"))
    }))]
    Rules(NEVec<Refusal>),
}

pub fn decoded(text: &[u8]) -> Result<Document, DocumentError> {
    let document = read::<Document>(text)?;
    let vendors = slots::broken(document.network, &document.forms, &document.environments);
    let local = document.local.iter().flat_map(|local| environment::kept(&Subject::Local, &local.containers, &local.daemons));
    let rules = app::broken(&document.apps).chain(vendors).chain(local).chain(environment::broken(&document)).collect();
    NEVec::try_from_vec(rules).map_or(Ok(document), |rules| Err(DocumentError::Rules(rules)))
}

pub(crate) fn duplicates<T>(ids: impl Iterator<Item = T>, by: Subject) -> impl Iterator<Item = Refusal>
where
    T: Ord + Clone,
    Subject: From<T>,
{
    let (mut seen, mut refused) = (BTreeSet::new(), BTreeSet::new());
    ids.filter(move |id| !seen.insert(id.clone()) && refused.insert(id.clone())).map(move |id| Refusal::Duplicate { subject: Subject::from(id), by: NEBTreeSet::new(by.clone()) })
}
