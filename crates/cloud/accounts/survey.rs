use core::fmt;
use std::{collections::BTreeSet, error::Report};

use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use itertools::{Either, Itertools};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::resource::{Holder, Lookup, ObjectReference, Observation, Ownership, Resource};
use crate::supplier::Supplier;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Records {
    pub objects: Vec<ObjectReference>,
    pub requests: BTreeSet<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(rename = "Surveyed{T}")]
pub struct Surveyed<T> {
    #[serde(flatten)]
    pub found: Observation<T>,
    pub holder: Holder,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested: Option<String>,
}

impl<T> fmt::Display for Surveyed<T> {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Observation { identity, name, location, .. } = &self.found;
        write!(line, "{}", identity.id)?;
        name.iter().filter(|name| **name != identity.id).try_for_each(|name| write!(line, " ({name})"))?;
        location.zone.as_ref().or(location.region.as_ref()).into_iter().try_for_each(|place| write!(line, " in {place}"))?;
        write!(line, " belongs to {}", self.holder)
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[schemars(rename = "{T}Survey")]
pub struct Survey<T> {
    pub managed: BTreeSet<&'static str>,
    pub resources: Vec<Surveyed<T>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "reported")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<ProviderError>,
}

impl<T: Resource> fmt::Display for Survey<T> {
    fn fmt(&self, lines: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { managed, resources, absent, failures } = self;
        if !managed.is_empty() {
            writeln!(lines, "{} fields an owner manages: {}", T::KIND, managed.iter().format(", "))?;
        }
        resources.iter().try_for_each(|held| writeln!(lines, "{} {held}", T::KIND))?;
        absent.iter().try_for_each(|id| writeln!(lines, "{} {id} is absent", T::KIND))?;
        failures.iter().try_for_each(|failure| writeln!(lines, "{} unread: {}", T::KIND, Report::new(failure)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn holder(&self, found: &Observation<T>, records: &Records, account: Option<&str>) -> Holder {
        let matches = |held: &ObjectReference| held.scope.as_ref().is_none_or(|scope| scope.contains(self.provider(), self.location())) && held.matches(self.provider(), account, found);
        Holder::of(found.owner.as_ref(), self.guarantees().ownership, |owner| {
            let mut candidates = records.objects.iter().filter(|held| held.is_of::<T>() && (owner.is_none() || held.owner == owner)).peekable();
            match candidates.peek() {
                None => owner.is_some_and(|request| records.requests.contains(&request)),
                Some(_) => candidates.any(matches),
            }
        })
    }

    pub fn survey<'survey>(&'survey self, records: &'survey Records, ids: &'survey [&'survey str]) -> BoxFuture<'survey, Survey<T>> {
        let survey = async move {
            let (mut discovered, undiscovered): (Vec<_>, Vec<_>) = self.discover().collect::<Vec<_>>().await.into_iter().partition_result();
            let known = ids.iter().map(|&id| {
                let position = discovered.iter().positions(|found| found.identity.id.eq_ignore_ascii_case(id)).exactly_one().ok();
                (id, position.and_then(|index| discovered.try_remove(index)))
            });
            let read = |(id, known): (&'survey str, Option<Observation<T>>)| {
                async move {
                    let found = if known.is_some() { Ok(known) } else { self.read(Lookup::Id(id)).await };
                    found.map(|found| (id.to_owned(), found)).map_err(ProviderError::unread(id))
                }
                .boxed()
            };
            let reads = known.map(read).collect::<Vec<_>>();
            let reads = stream::iter(reads).buffered(self.limits().concurrency.get()).collect::<Vec<_>>().await;
            let (reads, unread): (Vec<_>, Vec<_>) = reads.into_iter().partition_result();
            let (requested, absent): (Vec<_>, Vec<_>) = reads.into_iter().partition_map(|(id, found)| match found {
                Some(found) => Either::Left((found, Some(id))),
                None => Either::Right(id),
            });
            let absent = if undiscovered.is_empty() { absent } else { Vec::new() };
            discovered.retain(|found| requested.iter().all(|(read, _)| read.identity != found.identity));
            let objects = requested.into_iter().chain(discovered.into_iter().map(|found| (found, None))).collect::<Vec<_>>();
            let is_undecided = |found: &Observation<T>| found.observed.native_account().is_none() && (found.owning_request().is_some() || self.guarantees().ownership != Ownership::Writable);
            let needs_account = records.objects.iter().any(|held| held.account.is_some()) && objects.iter().any(|(found, _)| is_undecided(found));
            let identified = if needs_account { self.account().await } else { Ok(None) };
            let (account, unidentified) = identified.map_or_else(|error| (None, Some(error)), |account| (account, None));
            let resources = objects.into_iter().map(|(found, requested)| {
                let holder = self.holder(&found, records, found.observed.native_account().or(account.as_deref()));
                Surveyed { found, holder, requested }
            });
            Survey { managed: T::MANAGED.iter().copied().collect(), resources: resources.collect(), absent, failures: undiscovered.into_iter().chain(unread).chain(unidentified).collect() }
        };
        survey.boxed()
    }
}

fn reported<S: Serializer>(failures: &[ProviderError], serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(failures.iter().map(|failure| Report::new(failure).to_string())) }
