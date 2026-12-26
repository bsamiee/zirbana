use core::{fmt, iter};
use std::{collections::BTreeSet, error::Report};

use futures::{StreamExt, future::join_all};
use itertools::{Either, Itertools};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::resource::{Lookup, Observation, Owner, Recorded, is_same};
use crate::supplier::{Resource, Standing, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Records {
    pub objects: Vec<Recorded>,
    pub requests: BTreeSet<Uuid>,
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
            Some(Owner::Request(request)) if records.requests.contains(request) || records.objects.iter().any(|held| held.owner == Some(*request)) => Holder::Project,
            Some(Owner::Request(request)) => Holder::Another(*request),
            Some(Owner::Other(mark)) => Holder::Other(mark.clone()),
            None if self.marks() => Holder::Nobody,
            None if records.objects.iter().any(|held| found.is(self.provider(), &held.identity)) => Holder::Project,
            None => Holder::Unrecorded,
        }
    }

    pub async fn survey<'input>(&self, records: &Records, declared: &[Declaration<'input, T>]) -> Survey<T>
    where T::Change<'input>: Copy + Into<&'static str> {
        let (mut discovered, discovery_failures): (Vec<_>, Vec<_>) = self.discover().collect::<Vec<_>>().await.into_iter().partition_result();
        let requests = declared.iter().map(|declaration| {
            let position = discovered.iter().positions(|found| is_same(self.provider(), &found.identity.id, declaration.id)).exactly_one().ok();
            (declaration, position.and_then(|index| discovered.try_remove(index)))
        });
        let reads = join_all(requests.map(async |(declaration, known)| match known {
            Some(found) => Ok((declaration, Some(found))),
            None => self.read(Lookup::Id(declaration.id)).await.map(|found| (declaration, found)).map_err(ProviderError::unread(declaration.id)),
        }));
        let (reads, read_failures): (Vec<_>, Vec<_>) = reads.await.into_iter().partition_result();
        let (matched, absent): (Vec<_>, Vec<_>) =
            reads.into_iter().partition_map(|(declaration, found)| found.map_or_else(|| Either::Right(declaration.id.to_owned()), |found| Either::Left((Some(declaration), found))));
        discovered.retain(|found| !matched.iter().any(|(_, existing)| existing.is(self.provider(), &found.identity)));
        let resources = matched.into_iter().chain(discovered.into_iter().map(|found| (None, found))).map(|(desired, found)| {
            let holder = self.holder(&found, records);
            let comparisons = desired.map_or_else(Vec::new, |declaration| {
                iter::chain([("owner", holder.adoption())], declaration.changes.iter().map(|change| ((*change).into(), T::compare(&found, change, self.provider())))).collect()
            });
            Surveyed { found, holder, declared: comparisons }
        });
        Survey { managed: T::MANAGED.iter().copied().collect(), resources: resources.collect(), absent, failures: discovery_failures.into_iter().chain(read_failures).collect() }
    }
}

fn reported<S: Serializer>(failures: &[ProviderError], serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(failures.iter().map(|failure| Report::new(failure).to_string())) }
