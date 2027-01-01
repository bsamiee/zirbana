use core::fmt;
use std::{collections::BTreeSet, error::Report};

use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use itertools::{Either, Itertools};
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::resource::{Lookup, ObjectReference, Observation, Owner, Ownership, Resource};
use crate::supplier::Supplier;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Records {
    pub objects: Vec<ObjectReference>,
    pub requests: BTreeSet<Uuid>,
}

impl Records {
    fn holder<T: Resource>(&self, found: &Observation<T>, ownership: Ownership) -> Holder {
        let owner = found.owning_request();
        let mut recorded = self.objects.iter().filter(|held| held.is_of::<T>() && (owner.is_none() || held.owner == owner)).peekable();
        let is_ours = match recorded.peek() {
            None => owner.is_some_and(|request| self.requests.contains(&request)),
            Some(_) => recorded.any(|held| held.identity == found.identity),
        };
        match (&found.owner, ownership) {
            (Some(Owner::Other(mark)), _) => Holder::Other(mark.clone()),
            (None, Ownership::Writable) => Holder::Nobody,
            _ if is_ours => Holder::Project,
            (Some(Owner::Request(request)), _) => Holder::Another(*request),
            (None, Ownership::ReadOnly | Ownership::Unrecorded) => Holder::Unrecorded,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Surveyed<T> {
    pub found: Observation<T>,
    pub holder: Holder,
    pub requested: Option<String>,
}

impl<T> Surveyed<T> {
    pub fn is_named(&self, id: &str) -> bool { self.requested.as_deref() == Some(id) || self.found.identity.id.eq_ignore_ascii_case(id) }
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

#[derive(Debug)]
pub struct Survey<T> {
    pub resources: Vec<Surveyed<T>>,
    pub absent: Vec<String>,
    pub failures: Vec<ProviderError>,
}

impl<T: Resource> fmt::Display for Survey<T> {
    fn fmt(&self, lines: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { resources, absent, failures } = self;
        resources.iter().try_for_each(|held| writeln!(lines, "{} {held}", T::KIND))?;
        absent.iter().try_for_each(|id| writeln!(lines, "{} {id} is absent", T::KIND))?;
        failures.iter().try_for_each(|failure| writeln!(lines, "{} unread: {}", T::KIND, Report::new(failure)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn survey<'survey>(&'survey self, records: &'survey Records, ids: &'survey [&'survey str]) -> BoxFuture<'survey, Survey<T>> {
        let survey = async move {
            let (mut listed, mut failures): (Vec<_>, Vec<_>) = self.discover().collect::<Vec<_>>().await.into_iter().partition_result();
            let (is_whole, ownership) = (failures.is_empty(), self.guarantees().ownership);
            let unlisted = ids.iter().filter(|id| listed.iter().filter(|found| found.identity.id.eq_ignore_ascii_case(id)).exactly_one().is_err());
            let reads = unlisted.map(|&id| self.read(Lookup::Id(id)).map(move |found| found.map(|found| (id.to_owned(), found)).map_err(ProviderError::unread(id))).boxed());
            let reads = stream::iter(reads.collect::<Vec<_>>()).buffered(self.limits().concurrency.get()).collect::<Vec<_>>().await;
            let (reads, unread): (Vec<_>, Vec<_>) = reads.into_iter().partition_result();
            let (named, absent): (Vec<_>, Vec<_>) = reads.into_iter().partition_map(|(id, found)| match found {
                Some(found) => Either::Left((found, Some(id))),
                None => Either::Right(id),
            });
            listed.retain(|found| named.iter().all(|(read, _)| read.identity != found.identity));
            failures.extend(unread);
            let objects = named.into_iter().chain(listed.into_iter().map(|found| (found, None)));
            let resources = objects.map(|(found, requested)| {
                let holder = records.holder(&found, ownership);
                Surveyed { found, holder, requested }
            });
            Survey { resources: resources.collect(), absent: if is_whole { absent } else { Vec::new() }, failures }
        };
        survey.boxed()
    }
}
