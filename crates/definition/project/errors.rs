use core::fmt;
use std::{borrow::Cow, collections::BTreeMap};

use itertools::Itertools;
use petgraph::algo::astar;
use petgraph::graphmap::DiGraphMap;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::reference::{Address, Definition, Rewrite, Rewriter};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{} is not {expected}", found.as_ref().map_or_else(|| "the value".to_owned(), |text| format!("`{text}`")))]
pub struct InvalidValue {
    pub expected: Cow<'static, str>,
    pub found: Option<String>,
}

impl InvalidValue {
    pub fn new(expected: impl Into<Cow<'static, str>>, found: impl Into<String>) -> Self { Self { expected: expected.into(), found: Some(found.into()).filter(|text| !text.contains(['@', '"'])) } }

    pub fn withheld(expected: impl Into<Cow<'static, str>>) -> Self { Self { expected: expected.into(), found: None } }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, thiserror::Error)]
#[error("{at}: {reason}")]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DefinitionRefusal")]
pub struct Refusal {
    pub at: Site,
    pub reason: Box<str>,
    pub related: Box<[Site]>,
}

impl Refusal {
    pub(crate) fn beside(self, related: Site) -> Self { Self { related: Box::new([related]), ..self } }

    pub(crate) fn among(sites: impl IntoIterator<Item = Site>, reason: impl FnOnce(&Site) -> String) -> Option<Self> {
        let mut related = sites.into_iter().collect::<Vec<_>>();
        let at = related.pop()?;
        let reason = reason(related.first()?);
        Some(Self { related: related.into(), ..at.refuse(reason) })
    }
}

impl From<InvalidValue> for Refusal {
    fn from(value: InvalidValue) -> Self { Site::from(Subject::Backend).refuse(value.to_string()) }
}

impl<Owner> Rewrite<Owner> for Refusal {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        let Self { at, reason, related } = self;
        let mut site = |site: Site| Rewrite::<Definition>::rewritten(site, rewriter);
        let (at, related) = (site(at), related.into_iter().map(site).collect());
        Self { at, reason: rewriter.text(reason.into()).into(), related }
    }
}

// --- [SITES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, crate::Rewrite)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DefinitionSite")]
pub struct Site {
    pub subject: Subject,
    pub field: Pointer,
}

impl Site {
    pub fn key(&self, key: &(impl AsRef<str> + ?Sized)) -> Self { self.within([Segment::Key(key.as_ref().to_owned())]) }

    pub fn keys(&self, keys: &[&str]) -> Self { self.within(keys.iter().map(|&key| Segment::Key(key.to_owned()))) }

    pub(crate) fn case(&self, value: &impl Serialize) -> Self {
        let written = json!(value);
        self.within(written.as_object().into_iter().flat_map(|fields| fields.keys().cloned().map(Segment::Key)))
    }

    pub fn index(&self, index: usize) -> Self { self.within([Segment::Index(index)]) }

    pub fn rows<Rows>(&self, list: &str, rows: Rows) -> impl Iterator<Item = (Self, Rows::Item)> + Clone + use<Rows>
    where Rows: IntoIterator<IntoIter: Clone> {
        let at = self.key(list);
        rows.into_iter().enumerate().map(move |(index, row)| (at.index(index), row))
    }

    pub fn refuse(self, reason: impl Into<Box<str>>) -> Refusal { Refusal { at: self, reason: reason.into(), related: Box::default() } }

    pub(crate) fn faults<const N: usize>(&self, faults: [(&'static [&'static str], Option<String>); N]) -> impl Iterator<Item = Refusal> + use<N> {
        let at = self.clone();
        faults.into_iter().filter_map(move |(field, reason)| Some(at.keys(field).refuse(reason?)))
    }

    fn within(&self, segments: impl IntoIterator<Item = Segment>) -> Self { Self { subject: self.subject.clone(), field: self.field.join(segments) } }
}

impl<T> From<T> for Site
where Subject: From<T>
{
    fn from(subject: T) -> Self { Self { subject: subject.into(), field: Pointer::default() } }
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.field.0.as_slice() {
            [] => write!(f, "{}", self.subject),
            [_, ..] => write!(f, "{} {}", self.subject, self.field),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, derive_more::Display, strum::EnumTryAs, crate::Rewrite)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "DefinitionSubject")]
pub enum Subject {
    #[display("the backend")]
    Backend,
    #[display("`{_0}`")]
    Declared(Address),
}

impl<T> From<T> for Subject
where Address: From<T>
{
    fn from(value: T) -> Self { Self::Declared(value.into()) }
}

// --- [POINTERS]

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, crate::Rewrite)]
#[serde(transparent)]
#[schemars(rename = "DefinitionPointer")]
pub struct Pointer(pub Vec<Segment>);

impl Pointer {
    pub fn join(&self, segments: impl IntoIterator<Item = Segment>) -> Self { Self(self.0.iter().cloned().chain(segments).collect()) }
}

impl core::borrow::Borrow<[Segment]> for Pointer {
    fn borrow(&self) -> &[Segment] { &self.0 }
}

impl fmt::Display for Pointer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().enumerate().try_for_each(|(depth, segment)| match (depth, segment) {
            (_, Segment::Index(index)) => write!(f, "[{index}]"),
            (0, Segment::Key(key)) => f.write_str(key),
            (_, Segment::Key(key)) => write!(f, ".{key}"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, crate::Rewrite)]
#[serde(untagged)]
#[schemars(rename = "DefinitionPointerSegment")]
pub enum Segment {
    Index(usize),
    Key(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn grouped<K, V, C>(pairs: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, C>
where
    K: Ord,
    V: IntoIterator,
    C: Default + Extend<V::Item>,
{
    let mut groups = BTreeMap::<K, C>::new();
    for (key, values) in pairs {
        groups.entry(key).or_default().extend(values);
    }
    groups
}

pub fn repeated<K: Ord>(claims: impl IntoIterator<Item = (K, Site)>, reason: impl Fn(&K) -> String) -> Vec<Refusal> { contested(claims, |key, _| reason(key)) }

pub(crate) fn contested<K: Ord>(claims: impl IntoIterator<Item = (K, Site)>, reason: impl Fn(&K, &Site) -> String) -> Vec<Refusal> {
    let sites = grouped::<_, _, Vec<_>>(claims.into_iter().map(|(key, site)| (key, [site])));
    sites.into_iter().filter_map(|(key, sites)| Refusal::among(sites, |first| reason(&key, first))).collect()
}

pub(crate) fn divided<K: Ord, V: PartialEq>(claims: impl IntoIterator<Item = (K, V, Site)>, reason: impl Fn(&K) -> String) -> Vec<Refusal> {
    let objects = grouped::<_, _, Vec<_>>(claims.into_iter().map(|(object, value, at)| (object, [(value, at)])));
    let differing = objects.into_iter().filter(|(_, rows)| !rows.iter().map(|(value, _)| value).all_equal());
    differing.filter_map(|(object, rows)| Refusal::among(rows.into_iter().map(|(_, at)| at), |_| reason(&object))).collect()
}

pub(crate) fn circular(references: &[(Address, Address, Option<Site>)], relation: &str) -> Vec<Refusal> {
    let graph = DiGraphMap::<_, ()>::from_edges(references.iter().map(|(from, to, _)| (from, to)));
    let refused = references.iter().filter_map(|(from, to, at)| {
        let (_, way) = astar(&graph, to, |address| address == from, |_| 1_u32, |_| 0)?;
        let between = way.split_last().filter(|(_, between)| !between.is_empty()).map(|(_, between)| between.iter().map(|address| format!("`{address}`")).join(", "));
        Some(at.clone()?.refuse(format!("`{from}` {relation} itself{}", prefixed(", by way of ", between))))
    });
    refused.unique_by(|refusal| refusal.at.clone()).collect()
}

pub fn prefixed(prefix: &str, value: Option<impl fmt::Display>) -> impl fmt::Display { fmt::from_fn(move |out| value.iter().try_for_each(|value| write!(out, "{prefix}{value}"))) }

pub(crate) fn listed<K: Ord + fmt::Display>(list: &Site, keys: impl IntoIterator<Item = K>) -> Vec<Refusal> {
    contested(keys.into_iter().enumerate().map(|(index, key)| (key, list.index(index))), |key, first| format!("`{key}` is in this list already, at {}", first.field))
}
