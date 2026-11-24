//! The document a definition prints: its shape, and its decode with each failure named by field.
//!
//! The schema of that shape is the interface description, and `x-zirbana` states what a generator reads beside it: on a shape or a form,
//! `builder` with its name, the module that exports it, and its positional fields in order; on a field, `identity` where it holds the identity
//! of what its builder makes, or `fill` with the kernel value it takes; on a map, `attach` with the shape of the reference its builder attaches to
//! each value; on an identity shape, `kind` with the word that opens it.

use core::fmt;
use core::marker::PhantomData;
use core::str::FromStr;
use std::collections::BTreeSet;

use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeSeed as _;
use serde_json::Deserializer;
use serde_path_to_error::{Error, Track};
use serde_with::{DeserializeFromStr, serde_as};
use zirbana_types::{Name, Object, Refusal, Rule, Subject};

use crate::{Account, App, Environment, Local, account, app, environment};

/// Mark of a document this release printed: its `schema` equals the engine's version.
#[derive(Debug, PartialEq, Eq, DeserializeFromStr)]
pub struct Schema;

impl FromStr for Schema {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> { (s == env!("CARGO_PKG_VERSION")).then_some(Self).ok_or_else(|| Refusal::Value { rule: Rule::Schema, found: s.to_owned() }) }
}

/// One backend as its definition printed it, holding what its writer stated and nothing else.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "backend", "module": "zirbana", "positional": ["backend"] } }))]
pub struct Document {
    /// Release that printed this document.
    #[schemars(with = "String", extend("x-zirbana" = { "fill": "version" }))]
    pub schema: Schema,
    /// Name of the backend, which marks everything made for it.
    #[schemars(with = "String")]
    pub backend: Name,
    /// What the backend holds at its vendors.
    #[serde_as(deserialize_as = "Option<Object<Account>>")]
    #[serde(default)]
    pub account: Option<Account> = None,
    /// This computer, an environment every backend has whether or not it is stated.
    #[serde_as(deserialize_as = "Option<Object<Local>>")]
    #[serde(default)]
    pub local: Option<Local> = None,
    /// Apps of the backend, each of which every environment runs unless it narrows its apps.
    #[serde_as(deserialize_as = "Vec<Object<App>>")]
    #[serde(default)]
    pub apps: Vec<App> = Vec::new(),
    /// Environments of the backend beside `local`.
    #[serde_as(deserialize_as = "Vec<Object<Environment>>")]
    #[serde(default)]
    pub environments: Vec<Environment> = Vec::new(),
}

/// Why a document is refused: its text does not fit the shape, or it breaks rules across its fields.
#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    /// The first field the shape refuses, by its path, or the root for a missing key and for input after the document.
    #[error(transparent)]
    Shape(#[from] Error<serde_json::Error>),
    /// Every rule across fields the decoded document breaks.
    #[error("{}", fmt::from_fn(|formatter| {
        let (first, rest) = _0.split_first();
        write!(formatter, "{first}")?;
        rest.iter().try_for_each(|refusal| write!(formatter, "\n{refusal}"))
    }))]
    Rules(NEVec<Refusal>),
}

/// Decodes one JSON object of `T`, a list in its place and input after it refused, each failure at its field.
///
/// # Errors
/// The path of the first field refused, or the root for a missing key and for input after the object.
pub fn read<T>(bytes: &[u8]) -> Result<T, Error<serde_json::Error>>
where T: for<'de> Deserialize<'de> {
    let (mut json, mut track) = (Deserializer::from_slice(bytes), Track::new());
    let read = try {
        let value = Object::<T>(PhantomData).deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track))?;
        json.end()?;
        value
    };
    read.map_err(|source| Error::new(track.path(), source))
}

/// Decodes one document, or names the field that refused.
///
/// # Errors
/// The error holds the path of the first field the shape refuses, or the root for a missing key and for input after the document,
/// or else every rule across fields the document breaks.
pub fn decoded(text: &[u8]) -> Result<Document, DocumentError> {
    let document = read::<Document>(text)?;
    let vendors = account::broken(document.account.as_ref(), &document.environments);
    let local = document.local.iter().flat_map(|local| environment::kept(Subject::Local, &[], &local.containers, &local.daemons));
    let rules = app::broken(&document.apps).chain(vendors).chain(local).chain(environment::broken(&document)).collect();
    NEVec::try_from_vec(rules).map_or(Ok(document), |rules| Err(DocumentError::Rules(rules)))
}

/// Each identity, or row by the fields that make it, stated more than once in the scope `by`, once.
pub(crate) fn duplicates<T>(ids: impl Iterator<Item = T>, by: Subject) -> impl Iterator<Item = Refusal>
where
    T: Ord + Clone,
    Subject: From<T>,
{
    let (mut seen, mut refused) = (BTreeSet::new(), BTreeSet::new());
    ids.filter(move |id| !seen.insert(id.clone()) && refused.insert(id.clone())).map(move |id| Refusal::Duplicate { subject: Subject::from(id), by: NEBTreeSet::new(by.clone()) })
}
