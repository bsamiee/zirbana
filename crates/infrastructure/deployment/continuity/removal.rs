use core::fmt;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, RecordedName};
use zirbana_backup::{ArchiveId, Expiry, Need, Problem, Repository, RepositoryError};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_state::Scope;

use super::recovery::Open;
use super::{ArchivedData, Archives, ExclusionReason, data};
use crate::definition::disclosure::Withheld;
use crate::errors::failure::report;
use crate::host::each;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::record::Instance;
use crate::state::work::continuity::{Database, Restoration, Selector};
use crate::state::work::duties::ArchiveFolder;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[report(PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Removal {
    environment: Name,
    store: Withheld<Store>,
    source: ArchivedData,
    archive: ArchiveId,
    bytes: Option<u64>,
    digest: Option<String>,
    #[schemars(with = "Option<String>")]
    captured: Option<Timestamp>,
}

impl Removal {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Removed, DeploymentError> {
        operator.require_planned(&self.environment)?;
        let Self { environment, store, source, archive, .. } = &self;
        let (run, state, command) = (operator.run, operator.state().await?, format!("backup remove {environment}"));
        let archives = Archives::at(operator, &state, store)?;
        let deletion = run.bounded(async || archives.deletion(source.folder).await).await?;
        let scope = match source.data.home(&state).filter(|_| source.folder == ArchiveFolder::Backups) {
            Some((instance, name)) => Scope::default().reading([state.services.address(instance)]).reading(owners(&state, instance, name)),
            None => Scope::default().reading([&source.data]),
        };
        let removing = operator.overlapping(scope, &command, async |review| {
            run.bounded(async || {
                let (state, changed) = (review.state(), || refused(source, archive, "the archive changed after review. Plan its removal again"));
                (source.data.clone().within(source.folder, &state)? == *source).ok_or_else(changed)?;
                let current = archives.removal(&deletion, &state, source, archive).await?;
                current.as_ref().is_none_or(|current| *current == self).ok_or_else(changed)?;
                review.accept().await?;
                if current.is_some() {
                    deletion.remove(&source.subject, archive).await?;
                }
                Ok(Removed { source: source.clone(), archive: archive.clone(), was_absent: current.is_none(), forgotten: None })
            })
            .await
        });
        let removed = removing.await?;
        let forgotten = DeploymentError::contained(archives.forget_empty(&command).await)?.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not look for other archives in the store that the environment left. `backup prune --apply` looks again");
            None
        });
        Ok(Removed { forgotten, ..removed })
    }
}

impl fmt::Display for Removal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { store, source, archive, bytes, captured, .. } = self;
        write!(out, "Delete archive {archive} of `{source}` from {store}, ")?;
        match (bytes.map(bytesize::ByteSize), captured) {
            (Some(size), Some(captured)) => writeln!(out, "{size}, captured {captured}"),
            (Some(size), None) => writeln!(out, "{size}, which cannot be read"),
            (None, _) => writeln!(out, "which the store refuses to describe. Its content can be whole, and a lock on it is not shown"),
        }
    }
}

#[report]
pub struct Removed {
    pub source: ArchivedData,
    pub archive: ArchiveId,
    pub was_absent: bool,
    pub forgotten: Option<Withheld<Store>> = None,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { source, archive, was_absent, forgotten } = self;
        writeln!(out, "Archive {archive} of `{source}` {}", if *was_absent { "was already absent" } else { "is deleted" })?;
        forgotten.iter().try_for_each(|store| writeln!(out, "{store}, which the environment left, holds no archive of it any more"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operator<'_> {
    pub async fn archive_removal(&self, folder: ArchiveFolder, data: Selector, archive: &ArchiveId) -> Result<Removal, DeploymentError> {
        let state = self.state().await?;
        let (source, stores) = (&data.within(folder, &state)?, Archives::every(self, &state)?);
        let planning = async |archives: &Archives<'_>| archives.removal(&archives.deletion(folder).await?, &state, source, archive).await;
        let planned = self.run.bounded(async || Ok::<_, DeploymentError>(each(&stores, self.run.parallel, planning).await)).await?;
        let (planned, refusals): (Vec<_>, Vec<_>) = planned.into_iter().partition_result();
        let missing = || RepositoryError::Archive { subject: source.subject.clone(), id: archive.uuid, problem: Problem::Missing }.into();
        planned.into_iter().flatten().next().map_or_else(|| DeploymentError::all(refusals).and_then(|()| Err(missing())), Ok)
    }
}

impl Archives<'_> {
    async fn removal(&self, repository: &Repository, state: &Snapshot, source: &ArchivedData, archive: &ArchiveId) -> Result<Option<Removal>, DeploymentError> {
        let original = (source.folder == ArchiveFolder::Backups).then_some(&source.data);
        if let Some(Selector::Resource(owner)) = original {
            (matches!(owner.kind(), Kind::Volume | Kind::Bucket) && data::exclusion(state, owner).is_none_or(|reason| reason == ExclusionReason::Unpublished))
                .ok_or_else(|| refused(source, archive, "choose the current address of an archived bucket or standalone volume"))?;
        }
        let stored = match repository.find(&source.subject, &archive.clone().into()).await {
            Ok(None) => return Ok(None),
            Ok(Some(read)) => Ok(read),
            Err(RepositoryError::Unread(unread)) => Err(*unread),
            Err(error) => return Err(error.into()),
        };
        let (current, bytes, hold, expiry) = match &stored {
            Ok(read) => (read.id.clone(), Some(read.bytes), read.hold, Some(read.expiry)),
            Err(unread) => (unread.id.clone(), unread.bytes, unread.hold, None),
        };
        let is_awaited = original.is_some_and(|data| {
            let is_pinned = state.awaited_archives().any(|(lost, awaited)| data.selects(lost) && awaited.source.try_as_archive_ref().is_some_and(|awaited| archive.selects(&awaited.id)));
            is_pinned || Open::<Restoration>::of(state).is_some_and(|open| open.reserves(data, archive))
        });
        let is_reserved = is_awaited || repository.is_reserved(&source.subject, &current).await?;
        let need = match (expiry, Timestamp::now()) {
            _ if is_reserved => Some("a restore or machine recovery needs it".to_owned()),
            _ if let Some(held) = original.and_then(|data| data.protection(state)) => Some(format!("{held} is protected. Declare it with `protect` set to `false` and apply that first")),
            (Some(Expiry::At(end)), now) if end > now => Some(Need::Until(end).to_string()),
            (_, now) => hold.filter(|hold| hold.is_active(now)).map(|hold| Need::Held(hold).to_string()),
        };
        need.map_or(Ok(()), |reason| Err(refused(source, archive, reason)))?;
        let (captured, digest) = stored.ok().map(|read| (read.captured, hex::encode(read.sha256))).unzip();
        let (environment, store) = (self.operator.name().clone(), self.policy.store.clone().into());
        Ok(Some(Removal { environment, store, source: source.clone(), archive: current, bytes, digest, captured }))
    }
}

fn refused(source: &ArchivedData, archive: &ArchiveId, reason: impl fmt::Display) -> DeploymentError {
    DeploymentError::reported(FailureClass::Refused, reason.to_string()).during(format!("remove archive {archive} of `{source}`"))
}

// --- [PROTECTION]

impl Selector {
    pub(super) fn protection<'state>(&'state self, state: &'state Snapshot) -> Option<&'state Address> {
        let own = if let Self::Resource(owner) = self { state.protection(owner) } else { None };
        own.or_else(|| {
            let (instance, name) = self.home(state)?;
            owners(state, instance, name).find_map(|owner| state.protection(owner)).or_else(|| server_protection(state, instance))
        })
    }

    fn home<'state>(&'state self, state: &'state Snapshot) -> Option<(&'state Name, &'state str)> {
        match self {
            Self::Database(Database { instance, name }) => Some((instance, name)),
            Self::Resource(owner) if owner.kind() == Kind::Bucket => state.services.home(owner).or_else(|| {
                let on = |instance: &'state RecordedName| super::borrowed(state, instance).find(|(_, address)| *address == owner).map(|(object, _)| (&instance.0, object));
                state.services.instances.keys().find_map(on)
            }),
            Self::Resource(_) => None,
        }
    }
}

pub(super) fn server_protection<'state>(state: &'state Snapshot, instance: &Name) -> Option<&'state Address> {
    let server = &state.services.address(instance);
    state.protections(server).find(|held| server.contains(held))
}

pub(super) fn databases(state: &Snapshot, instance: &RecordedName) -> BTreeSet<Database> {
    let named = shares(state, instance).map(|(object, _)| Database { instance: instance.clone(), name: object.to_owned() });
    named.chain([Database::key_value(instance.clone())]).collect()
}

fn owners<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let is_whole = matches!(state.services.instances.get(instance).and_then(Instance::engine), Some(ServiceEngine::KeyValue(_)));
    shares(state, instance).filter(move |(object, _)| is_whole || *object == name).map(|(_, owner)| owner)
}

fn shares<'state>(state: &'state Snapshot, instance: &Name) -> impl Iterator<Item = (&'state str, &'state Address)> {
    state.services.instances.get(instance).into_iter().flat_map(Instance::shares).chain(super::borrowed(state, instance))
}
