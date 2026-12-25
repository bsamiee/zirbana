use core::{fmt, iter};
use std::collections::BTreeSet;
use std::error::Report;

use futures::StreamExt;
use futures::future::join_all;
use itertools::{Either, Itertools};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::resource::{Identity, Lookup, Observation, Owner, Recorded, is_same};
use crate::supplier::{Resource, Standing, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Records {
    pub objects: Vec<Recorded>,
    pub requests: BTreeSet<Uuid>,
}

impl Records {
    fn has_requested(&self, request: Uuid) -> bool { self.requests.contains(&request) || self.objects.iter().any(|held| held.owner == Some(request)) }
}

#[derive(Debug, Clone)]
pub struct Declaration<'input, T: Resource> {
    pub id: &'input str,
    pub changes: Vec<T::Change<'input>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Holder {
    #[display("this project")]
    Project,
    #[display("another project through request {_0}")]
    Another(Uuid),
    #[display("{_0:?}")]
    Other(String),
    #[display("nobody")]
    Nobody,
    #[display("an owner the provider does not record")]
    Unrecorded,
}

impl Holder {
    #[must_use]
    pub const fn adoption(&self) -> Standing {
        match self {
            Self::Project | Self::Unrecorded => Standing::Settled,
            Self::Nobody => Standing::Differs,
            Self::Another(_) | Self::Other(_) => Standing::Refused(Refusal::Foreign),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Surveyed<T> {
    #[serde(flatten)]
    pub found: Observation<T>,
    pub holder: Holder,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub declared: Vec<(&'static str, Standing)>,
}

impl<T> Surveyed<T> {
    pub fn conflicts(&self) -> impl Iterator<Item = (&'static str, Refusal)> {
        self.declared.iter().filter_map(|(field, standing)| if let Standing::Refused(refusal) = standing { Some((*field, *refusal)) } else { None })
    }
}

impl<T> fmt::Display for Surveyed<T> {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Observation { identity, name, location, .. } = &self.found;
        write!(line, "{}", identity.id)?;
        name.iter().filter(|name| **name != identity.id).try_for_each(|name| write!(line, " ({name})"))?;
        location.zone.as_ref().or(location.region.as_ref()).into_iter().try_for_each(|place| write!(line, " in {place}"))?;
        write!(line, " belongs to {}", self.holder)?;
        self.declared.iter().filter(|(_, standing)| *standing != Standing::Settled).try_for_each(|(field, standing)| write!(line, ", {field} {standing}"))
    }
}

#[derive(Debug, Serialize)]
pub struct Survey<T> {
    pub managed: BTreeSet<&'static str>,
    pub resources: Vec<Surveyed<T>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "reported")]
    pub failures: Vec<ProviderError>,
}

impl<T> Survey<T> {
    #[must_use]
    pub fn lines(&self, kind: &str) -> impl fmt::Display {
        fmt::from_fn(move |line| {
            if !self.managed.is_empty() {
                writeln!(line, "{kind} fields an owner manages: {}", self.managed.iter().format(", "))?;
            }
            self.resources.iter().try_for_each(|held| writeln!(line, "{kind} {held}"))?;
            self.absent.iter().try_for_each(|id| writeln!(line, "{kind} {id} is absent"))?;
            self.failures.iter().try_for_each(|failure| writeln!(line, "{kind} unread: {}", Report::new(failure)))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Resource> dyn Supplier<T> + '_ {
    #[must_use]
    pub fn holder(&self, found: &Observation<T>, records: &Records) -> Holder {
        match &found.owner {
            Some(Owner::Request(request)) if records.has_requested(*request) => Holder::Project,
            Some(Owner::Request(request)) => Holder::Another(*request),
            Some(Owner::Other(mark)) => Holder::Other(mark.clone()),
            None if self.marks() => Holder::Nobody,
            None if records.objects.iter().any(|held| found.is(self.provider(), &held.identity)) => Holder::Project,
            None => Holder::Unrecorded,
        }
    }

    pub async fn survey<'input>(&self, records: &Records, declared: &[Declaration<'input, T>]) -> Survey<T>
    where T::Change<'input>: Copy + Into<&'static str> {
        let (mut listed, unlisted): (Vec<_>, Vec<_>) = self.discover().collect::<Vec<_>>().await.into_iter().partition_result();
        let stated = declared.iter().map(|wanted| {
            let sole = listed.iter().positions(|held| is_same(self.provider(), &held.identity.id, wanted.id)).exactly_one().ok();
            let held = sole.and_then(|at| listed.try_remove(at));
            (wanted, held.map(|held| Observation { identity: Identity { id: wanted.id.to_owned(), ..held.identity }, ..held }))
        });
        let stated = stated.collect::<Vec<_>>();
        let answered = join_all(stated.into_iter().map(async |(wanted, held)| match held {
            Some(found) => Ok((wanted, Some(found))),
            None => self.read(Lookup::Id(wanted.id)).await.map(|found| (wanted, found)).map_err(ProviderError::unread(wanted.id)),
        }));
        let (answered, unread): (Vec<_>, Vec<_>) = answered.await.into_iter().partition_result();
        let (named, absent): (Vec<_>, Vec<_>) = answered.into_iter().partition_map(|(wanted, found)| found.map_or_else(|| Either::Right(wanted.id.to_owned()), |found| Either::Left((wanted, found))));
        let others = listed.into_iter().filter(|held| !named.iter().any(|(_, found)| found.is(self.provider(), &held.identity))).collect::<Vec<_>>();
        let others = others.into_iter().map(|found| (self.holder(&found, records), found)).map(|(holder, found)| Surveyed { found, holder, declared: Vec::new() });
        let named = named.into_iter().map(|(wanted, found)| {
            let holder = self.holder(&found, records);
            let changes = wanted.changes.iter().map(|change| ((*change).into(), T::compare(&found, change, self.provider())));
            let standings = iter::once(("owner", holder.adoption())).chain(changes).collect();
            Surveyed { found, holder, declared: standings }
        });
        Survey { managed: T::MANAGED.iter().copied().collect(), resources: named.chain(others).collect(), absent, failures: unlisted.into_iter().chain(unread).collect() }
    }
}

fn reported<S: Serializer>(failures: &[ProviderError], serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(failures.iter().map(|failure| Report::new(failure).to_string())) }
