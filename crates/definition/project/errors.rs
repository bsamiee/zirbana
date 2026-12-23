use core::fmt;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::machine::AssetKey;
use crate::names::Name;
use crate::reference::{Id, Kind, Owner, ProcessReference, ZoneId};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{found}` is not {expected}")]
pub struct InvalidValue {
    pub expected: Cow<'static, str>,
    pub found: String,
}

impl InvalidValue {
    pub fn new(expected: impl Into<Cow<'static, str>>, found: impl Into<String>) -> Self { Self { expected: expected.into(), found: found.into() } }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{at}: {reason}")]
pub struct Refusal {
    pub at: Site,
    pub reason: Box<str>,
    pub related: Box<[Site]>,
}

impl From<InvalidValue> for Refusal {
    fn from(value: InvalidValue) -> Self { Site::from(Subject::Backend).refuse(value.to_string()) }
}

// --- [SITES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Site {
    pub subject: Subject,
    pub field: Pointer,
    declaration: Option<Arc<Pointer>>,
}

impl Site {
    #[must_use]
    pub fn key(&self, key: &(impl AsRef<str> + ?Sized)) -> Self { self.within([Segment::Key(key.as_ref().to_owned())]) }

    #[must_use]
    pub fn keys(&self, keys: &[&str]) -> Self { self.within(keys.iter().map(|&key| Segment::Key(key.to_owned()))) }

    #[must_use]
    pub fn index(&self, index: usize) -> Self { self.within([Segment::Index(index)]) }

    #[must_use]
    pub fn refuse(self, reason: impl Into<Box<str>>) -> Refusal { Refusal { at: self, reason: reason.into(), related: Box::default() } }

    pub(crate) fn declaration(&self, subject: impl Into<Subject>) -> Self { Self { subject: subject.into(), field: Pointer::default(), declaration: self.position().map(Arc::new) } }

    pub(crate) fn position(&self) -> Option<Pointer> {
        let field = || self.field.0.iter().cloned();
        match (&self.declaration, &self.subject) {
            (Some(declaration), _) => Some(declaration.join(field())),
            (None, Subject::Backend) => Some(self.field.clone()),
            (None, Subject::Local) => Some(Pointer(core::iter::once(Segment::Key(crate::reference::LOCAL.to_owned())).chain(field()).collect())),
            (None, _) => None,
        }
    }

    fn within(&self, segments: impl IntoIterator<Item = Segment>) -> Self { Self { subject: self.subject.clone(), field: self.field.join(segments), declaration: self.declaration.clone() } }
}

impl<T> From<T> for Site
where Subject: From<T>
{
    fn from(subject: T) -> Self { Self { subject: subject.into(), field: Pointer::default(), declaration: None } }
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.field.0.as_slice() {
            [] => write!(f, "{}", self.subject),
            [_, ..] => write!(f, "{} {}", self.subject, self.field),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Subject {
    #[display("the backend")]
    Backend,
    #[display("`local`")]
    Local,
    #[display("`{kind}:{name}`")]
    Named { kind: Kind, name: Name },
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("`{_0}`")]
    Owner(Owner),
    #[display("network `{_0}`")]
    Network(Name),
    #[display("{_0}")]
    MachineAsset(AssetKey),
    #[display("`{_0}`")]
    Zone(ZoneId),
}

impl<const KIND: Kind> From<&Id<KIND>> for Subject {
    fn from(value: &Id<KIND>) -> Self { Self::Named { kind: KIND, name: value.name().clone() } }
}

// --- [POINTERS]

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Pointer(pub Vec<Segment>);

impl Pointer {
    #[must_use]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Segment {
    Index(usize),
    Key(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn grouped<K, V, C>(pairs: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, C>
where
    K: Ord,
    V: IntoIterator,
    C: Default + Extend<V::Item>,
{
    pairs.into_iter().fold(BTreeMap::new(), |mut groups, (key, values)| {
        groups.entry(key).or_default().extend(values);
        groups
    })
}

pub fn repeated<K: Ord>(claims: impl IntoIterator<Item = (K, Site)>, reason: impl Fn(&K) -> String) -> Vec<Refusal> {
    let sites = grouped::<_, _, Vec<_>>(claims.into_iter().map(|(key, site)| (key, [site])));
    let refused = sites.into_iter().filter_map(|(key, mut related)| {
        let at = related.pop()?;
        (!related.is_empty()).then(|| Refusal { related: related.into(), ..at.refuse(reason(&key)) })
    });
    refused.collect()
}

pub(crate) fn listed<K: Ord + fmt::Display>(list: &Site, keys: impl IntoIterator<Item = K>) -> Vec<Refusal> {
    repeated(keys.into_iter().enumerate().map(|(index, key)| (key, list.index(index))), |key| format!("`{key}` is stated more than once"))
}
