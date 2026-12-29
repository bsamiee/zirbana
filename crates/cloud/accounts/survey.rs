use core::{fmt, iter};
use std::{collections::BTreeSet, error::Report};

use futures::{
    FutureExt, StreamExt,
    future::{BoxFuture, OptionFuture},
    stream,
};
use itertools::{Either, Itertools};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use crate::comparison::SyncStatus;
use crate::errors::{ProviderError, Refusal};
use crate::resource::{Lookup, ObjectReference, Observation, Owner, is_same};
use crate::supplier::{CONCURRENT_READS, Resource, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Records {
    pub objects: Vec<ObjectReference>,
    pub requests: BTreeSet<Uuid>,
}

#[derive(Debug, Clone)]
pub struct Declaration<'input, C> {
    pub id: &'input str,
    changes: Vec<(&'static str, C)>,
}

impl<'input, C: Copy + Into<&'static str>> Declaration<'input, C> {
    pub fn new(id: &'input str, changes: impl IntoIterator<Item = C>) -> Self { Self { id, changes: changes.into_iter().map(|change| (change.into(), change)).collect() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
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
    pub(crate) fn of(owner: Option<&Owner>, marks: bool, recorded: impl FnOnce(Option<Uuid>) -> bool) -> Self {
        match owner {
            Some(Owner::Other(mark)) => Self::Other(mark.clone()),
            None if marks => Self::Nobody,
            _ if recorded(owner.and_then(Owner::request)) => Self::Project,
            Some(Owner::Request(request)) => Self::Another(*request),
            None => Self::Unrecorded,
        }
    }

    #[must_use]
    pub const fn adoption(&self) -> SyncStatus {
        match self {
            Self::Project | Self::Unrecorded => SyncStatus::Synced,
            Self::Nobody => SyncStatus::OutOfSync,
            Self::Another(_) | Self::Other(_) => SyncStatus::Refused(Refusal::Foreign),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Surveyed<T> {
    #[serde(flatten)]
    pub found: Observation<T>,
    pub holder: Holder,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub declared: Vec<(&'static str, SyncStatus)>,
}

impl<T> fmt::Display for Surveyed<T> {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Observation { identity, name, location, .. } = &self.found;
        write!(line, "{}", identity.id)?;
        name.iter().filter(|name| **name != identity.id).try_for_each(|name| write!(line, " ({name})"))?;
        location.zone.as_ref().or(location.region.as_ref()).into_iter().try_for_each(|place| write!(line, " in {place}"))?;
        write!(line, " belongs to {}", self.holder)?;
        self.declared.iter().filter(|(_, standing)| *standing != SyncStatus::Synced).try_for_each(|(field, standing)| write!(line, ", {field} {standing}"))
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Survey<T> {
    pub managed: BTreeSet<&'static str>,
    pub resources: Vec<Surveyed<T>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "reported")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<ProviderError>,
}

struct Observations<T> {
    discovered: Vec<Observation<T>>,
    matched: Vec<(usize, String, Observation<T>)>,
    absent: Vec<String>,
    failures: Vec<ProviderError>,
    account: Option<String>,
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
    pub fn holder(&self, found: &Observation<T>, records: &Records, account: Option<&str>) -> Holder {
        let matches = |held: &ObjectReference| held.scope.as_ref().is_none_or(|scope| scope.contains(self.provider(), self.location())) && held.matches(self.provider(), account, found);
        Holder::of(found.owner.as_ref(), self.marks(), |owner| {
            let mut candidates = records.objects.iter().filter(|held| owner.is_none() || held.owner == owner).peekable();
            match candidates.peek() {
                None => owner.is_some_and(|request| records.requests.contains(&request)),
                Some(_) => candidates.any(matches),
            }
        })
    }

    pub fn survey<'survey, 'input, C: Sync>(&'survey self, records: &'survey Records, declared: &'survey [Declaration<'input, C>]) -> BoxFuture<'survey, Survey<T>>
    where T: Resource<Change<'input> = C> {
        let identify_account = records.objects.iter().any(|held| held.account.is_some());
        let ids = declared.iter().map(|declaration| declaration.id.to_owned()).collect();
        self.observe(identify_account, ids)
            .map(move |Observations { discovered, matched, absent, failures, account }| {
                let held = |found: &Observation<T>| self.holder(found, records, found.observed.native_account().or(account.as_deref()));
                let matched = matched.into_iter().map(|(index, id, found)| {
                    let holder = held(&found);
                    let changes = declared.get(index).into_iter().flat_map(|declaration| &declaration.changes);
                    let comparisons = changes.map(|(field, change)| (*field, self.compare(&found, change).status()));
                    let standings = iter::chain([("owner", holder.adoption())], comparisons).collect();
                    Surveyed { found, holder, requested: Some(id), declared: standings }
                });
                let unrequested = discovered.into_iter().map(|found| {
                    let holder = held(&found);
                    Surveyed { found, holder, requested: None, declared: Vec::new() }
                });
                Survey { managed: T::MANAGED.iter().copied().collect(), resources: matched.chain(unrequested).collect(), absent, failures }
            })
            .boxed()
    }

    async fn observe(&self, identify_account: bool, ids: Vec<String>) -> Observations<T> {
        let (mut discovered, discovery_failures): (Vec<_>, Vec<_>) = self.discover().collect::<Vec<_>>().await.into_iter().partition_result();
        let requests = ids
            .into_iter()
            .map(|id| {
                let position = discovered.iter().positions(|found| is_same(self.provider(), &found.identity.id, &id)).exactly_one().ok();
                (id, position.and_then(|index| discovered.try_remove(index)))
            })
            .collect::<Vec<_>>();
        let reads = stream::iter(requests).map(|(id, known)| self.read_requested(id, known)).buffered(CONCURRENT_READS).collect::<Vec<_>>().await;
        let (reads, read_failures): (Vec<_>, Vec<_>) = reads.into_iter().enumerate().map(|(index, found)| found.map(|(id, found)| (index, id, found))).partition_result();
        let (matched, absent): (Vec<_>, Vec<_>) = reads.into_iter().partition_map(|(index, id, found)| match found {
            Some(found) => Either::Left((index, id, found)),
            None => Either::Right(id),
        });
        let needs_account = |found: &Observation<T>| found.observed.native_account().is_none() && (found.owning_request().is_some() || !self.marks());
        let read_account = (identify_account && discovered.iter().chain(matched.iter().map(|(_, _, found)| found)).any(needs_account)).then(|| self.account());
        let (account, unread) = match OptionFuture::from(read_account).await.transpose() {
            Ok(account) => (account.flatten(), None),
            Err(error) => (None, Some(error)),
        };
        discovered.retain(|found| {
            !matched.iter().any(|(_, _, existing)| {
                existing.observed.native_account() == found.observed.native_account() && existing.location.contains(self.provider(), &found.location) && existing.is(self.provider(), &found.identity)
            })
        });
        Observations { discovered, matched, absent, failures: discovery_failures.into_iter().chain(read_failures).chain(unread).collect(), account }
    }

    async fn read_requested(&self, id: String, known: Option<Observation<T>>) -> Result<(String, Option<Observation<T>>), ProviderError> {
        let found = match known {
            Some(found) => Some(found),
            None => self.read(Lookup::Id(&id)).await.map_err(ProviderError::unread(&id))?,
        };
        Ok((id, found))
    }
}

fn reported<S: Serializer>(failures: &[ProviderError], serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(failures.iter().map(|failure| Report::new(failure).to_string())) }
