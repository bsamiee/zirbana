//! The document a definition prints: its shape, and its decode with each failure named by field.
//!
//! The schema of that shape is the interface description, and `x-zirbana` states what a generator reads beside it: on a shape or a form,
//! `builder` with its name, the module that exports it, and its positional fields in order; on a field, `identity` where it holds the identity
//! of what its builder makes, or `fill` with the kernel value it takes; on an identity shape, `kind` with the word that opens it.

use core::fmt;
use core::marker::PhantomData;
use core::str::FromStr;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeSeed as _;
use serde_json::Deserializer;
use serde_path_to_error::{Error, Track};
use serde_with::{DeserializeFromStr, serde_as};
use zirbana_types::{Formed, Id, Kind, Name, Object, Refusal, Rule, Subject, Word};

use crate::{Account, App, Bucket, Capacity, Form, Local, Member, account, app, local};

/// Mark of a document this release printed: its `schema` equals the engine's version.
#[derive(Debug, PartialEq, Eq, DeserializeFromStr)]
pub struct Schema;

impl FromStr for Schema {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        /// Release of the engine, the one schema it reads.
        const ENGINE: &str = env!("CARGO_PKG_VERSION");
        (s == ENGINE).then_some(Self).ok_or_else(|| Refusal::Value { rule: Rule::Schema, found: s.to_owned() })
    }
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
    pub account: Option<Account>,
    /// This computer, an environment every backend has whether or not it is stated.
    #[serde_as(deserialize_as = "Option<Object<Local>>")]
    pub local: Option<Local>,
    /// Apps of the backend, each of which every environment runs unless it narrows its apps.
    #[serde_as(deserialize_as = "Vec<Object<App>>")]
    #[serde(default)]
    pub apps: Vec<App>,
    /// Environments of the backend beside `local`.
    #[serde_as(deserialize_as = "Vec<Object<Environment>>")]
    #[serde(default)]
    pub environments: Vec<Environment>,
}

/// An environment of the backend: the machines it places things on, and the forms, members, and backup its parts take.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "environment", "module": "zirbana", "positional": ["id"] } }))]
pub struct Environment {
    /// Identity of this environment: `environment:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Environment }>,
    /// Machines this environment can place things on, each of which sits in this environment alone.
    #[serde_as(deserialize_as = "Vec<Object<Machine>>")]
    #[serde(default)]
    pub machines: Vec<Machine>,
    /// Each category that takes a vendor's form, against `hosting`.
    #[serde_as(deserialize_as = "Vec<Word<Form>>")]
    #[serde(default)]
    pub forms: Vec<Form>,
    /// Each category served by a member other than its default.
    #[serde_as(deserialize_as = "Vec<Word<Member>>")]
    #[serde(default)]
    pub members: Vec<Member>,
    /// Where every stateful part of this environment backs up.
    #[serde_as(deserialize_as = "Option<Formed<Bucket>>")]
    pub backup: Option<Bucket>,
}

/// A machine of an environment, and what it runs on.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "machine", "module": "zirbana", "positional": ["id", "capacity"] } }))]
pub struct Machine {
    /// Identity of this machine: `machine:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Machine }>,
    /// What it runs on.
    #[serde_as(deserialize_as = "Formed<Capacity>")]
    pub capacity: Capacity,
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

/// Decodes one document, or names the field that refused.
///
/// # Errors
/// The error holds the path of the first field the shape refuses, or the root for a missing key and for input after the document,
/// or else every rule across fields the document breaks.
pub fn decoded(text: &[u8]) -> Result<Document, DocumentError> {
    let (mut json, mut track) = (Deserializer::from_slice(text), Track::new());
    let document = Object::<Document>(PhantomData)
        .deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track))
        .and_then(|decoded| json.end().map(|()| decoded))
        .map_err(|source| Error::new(track.path(), source))?;
    let vendors = account::broken(document.account.as_ref(), &document.environments);
    let rules = document.local.iter().flat_map(local::broken).chain(app::broken(&document.apps)).chain(vendors).collect();
    NEVec::try_from_vec(rules).map_or(Ok(document), |rules| Err(DocumentError::Rules(rules)))
}

/// Each identity declared more than once in the scope `by`, once.
pub(crate) fn repeated<'id, T>(ids: impl Iterator<Item = &'id T>, by: Subject) -> impl Iterator<Item = Refusal>
where
    T: Ord + 'id,
    Subject: From<&'id T>,
{
    let (mut seen, mut refused, by) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::from([by]));
    ids.filter(move |id| !seen.insert(*id) && refused.insert(*id)).map(move |id| Refusal::Repeated { subject: Subject::from(id), by: by.clone() })
}
