use core::fmt;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::error::Report;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, RecordedName};
use zirbana_backup::{Archive, ArchiveId, Defect, Expiry, Hold, Problem, Repository, RepositoryError, Subject, Unread};
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use super::recovery::Open;
use super::{Archives, data, lost_machine, sanitized};
use crate::DeploymentError;
use crate::definition::disclosure::Withheld;
use crate::operator::Operator;
use crate::retirement::RemovalError;
use crate::retirement::report::Reason;
use crate::state::Snapshot;
use crate::state::record::Engine;
use crate::state::work::continuity::{Database, Restoration, Selector};
use crate::state::work::duties::ArchiveFolder;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Removal {
    backend: Name,
    pub(crate) environment: Name,
    store: Withheld<Store>,
    source: Source,
    subject: Subject,
    archive: ArchiveId,
    bytes: Option<u64>,
    digest: Option<String>,
    #[schemars(with = "Option<String>")]
    captured: Option<Timestamp>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "ArchivedSource")]
pub enum Source {
    #[display("the sanitized copy of {_0}")]
    Sanitized(Address),
    #[serde(untagged)]
    Original(Selector),
}

impl Source {
    const fn folder(&self) -> ArchiveFolder {
        match self {
            Self::Sanitized(_) => ArchiveFolder::Sanitized,
            Self::Original(_) => ArchiveFolder::Backups,
        }
    }

    const fn original(&self) -> Option<&Selector> { if let Self::Original(selector) = self { Some(selector) } else { None } }

    fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Sanitized(owner) => sanitized::subject(owner),
            Self::Original(selector) => selector.subject(state),
        }
    }

    fn scope(&self, state: &Snapshot) -> Scope {
        match self {
            Self::Original(selector) if let Some((instance, name)) = selector.home(state) => Scope::default().reading([state.services.address(instance)]).reading(owners(state, instance, name)),
            Self::Sanitized(owner) | Self::Original(Selector::Resource(owner)) => Scope::default().reading([owner]),
            Self::Original(Selector::Database(_)) => Scope::default(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub source: Source,
    pub archive: ArchiveId,
    pub was_absent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forgotten: Option<Withheld<Store>>,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { source, archive, was_absent, forgotten } = self;
        writeln!(out, "Archive {archive} of `{source}` {}", if *was_absent { "was already absent" } else { "is deleted" })?;
        forgotten.iter().try_for_each(|store| writeln!(out, "{store}, which the environment left, holds no archive of it any more"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REMOVAL]

impl Operator<'_> {
    pub async fn archive_removal(&self, source: &Source, archive: &ArchiveId) -> Result<Removal, DeploymentError> {
        let state = self.state().await?;
        let stores = Archives::every(self, &state)?;
        let planning = self.run.bounded(async || {
            let mut refusals = Vec::new();
            for archives in &stores {
                let planning = async { archives.removal(&archives.deletion(source.folder()).await?, &state, source, archive).await };
                match planning.await {
                    Ok(Some(removal)) => return Ok(removal),
                    Ok(None) => {}
                    Err(refusal) => refusals.push(refusal),
                }
            }
            DeploymentError::all(refusals)?;
            Err(RepositoryError::Archive { subject: source.subject(&state), id: archive.id, problem: Problem::Missing }.into())
        });
        planning.await
    }
}

impl Removal {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Removed, DeploymentError> {
        let Self { backend, environment, store, source, archive, .. } = &self;
        operator.require_own(backend, environment)?;
        let (run, state, command) = (operator.run, operator.state().await?, format!("backup remove {environment}"));
        let archives = Archives::at(operator, &state, store)?;
        let deletion = run.bounded(async || archives.deletion(source.folder()).await).await?;
        let removing = operator.overlapping(source.scope(&state), &command, async |review| {
            run.bounded(async || {
                let current = archives.removal(&deletion, &review.state(), source, archive).await?;
                current
                    .as_ref()
                    .map_or_else(|| source.subject(&review.state()) == self.subject, |current| *current == self)
                    .ok_or_else(|| refused(source, archive, "the archive changed after review. Plan its removal again"))?;
                review.accept().await?;
                if current.is_some() {
                    deletion.remove(&self.subject, archive).await?;
                }
                Ok(Removed { source: source.clone(), archive: archive.clone(), was_absent: current.is_none(), forgotten: None })
            })
            .await
        });
        let removed = removing.await?;
        let forgotten = DeploymentError::contained(archives.forget_empty(&command).await)?.unwrap_or_else(|error| {
            tracing::warn!(error = %Report::new(error), "could not look for other archives in the store that the environment left. `backup prune --apply` looks again");
            None
        });
        Ok(Removed { forgotten, ..removed })
    }
}

impl Archives<'_> {
    async fn removal(&self, repository: &Repository, state: &Snapshot, source: &Source, archive: &ArchiveId) -> Result<Option<Removal>, DeploymentError> {
        let subject = source.subject(state);
        if let Source::Original(Selector::Resource(owner)) = source {
            (matches!(owner.kind(), Kind::Volume | Kind::Bucket) && data::covered(state, owner))
                .ok_or_else(|| refused(source, archive, "choose the current address of an archived bucket or standalone volume"))?;
        }
        let stored = match repository.find(&subject, archive).await {
            Ok(None) => return Ok(None),
            Ok(Some(read)) => Ok(read),
            Err(RepositoryError::Unread(unread)) => Err(*unread),
            Err(error) => return Err(error.into()),
        };
        let current = stored.as_ref().map_or_else(ArchiveId::from, ArchiveId::from);
        let (bytes, hold) = match &stored {
            Ok(Archive { bytes, hold, .. }) | Err(Unread { defect: Defect::Malformed { bytes, hold, .. }, .. }) => (Some(*bytes), *hold),
            Err(Unread { defect: Defect::Undescribed { .. }, .. }) => (None, None),
        };
        let is_awaited = source.original().is_some_and(|source| {
            let awaited = lost_machine::Awaited::of(state);
            let is_pinned = awaited.iter().any(|(data, awaited)| source.selects(data) && awaited.source.archive().is_some_and(|awaited| archive.selects(awaited)));
            is_pinned || Open::<Restoration>::of(state).is_some_and(|open| open.reserves(source, archive))
        });
        let reserved = is_awaited || repository.is_reserved(&subject, &current).await?;
        (!reserved).then_some(()).ok_or_else(|| refused(source, archive, "a restore or machine recovery needs it"))?;
        let now = Timestamp::now();
        let former = stored.as_ref().ok().and_then(|read| match read.expiry {
            Expiry::At(end) if end > now => Some(format!("the restore keeps the former contents until {end}")),
            Expiry::At(_) | Expiry::Scheduled | Expiry::Never => None,
        });
        let kept = source.original().and_then(|source| source.protection(state)).map(|held| Reason::Protected(held.clone()).to_string()).or(former).or_else(|| {
            match hold.filter(|hold| hold.is_active(now))? {
                Hold::Until(end) => Some(format!("a lock keeps it until {end}")),
                Hold::Indefinite => Some("a hold without an end keeps it. Lift that hold in the bucket first".to_owned()),
            }
        });
        kept.map_or(Ok(()), |reason| Err(refused(source, archive, reason)))?;
        let (captured, digest) = stored.ok().map(|read| (read.captured, hex::encode(read.sha256))).unzip();
        let (backend, environment, store) = (self.operator.document.backend.clone(), self.operator.name().clone(), self.policy.store.clone().into());
        Ok(Some(Removal { backend, environment, store, source: source.clone(), subject, archive: current, bytes, digest, captured }))
    }
}

// --- [PROTECTION]

impl Selector {
    fn home<'state>(&'state self, state: &'state Snapshot) -> Option<(&'state Name, &'state str)> {
        match self {
            Self::Database(Database { instance, name }) => Some((instance, name)),
            Self::Resource(owner) if owner.kind() == Kind::Bucket => state.services.home(owner).or_else(|| {
                let request = state.record(owner)?.current.as_ref()?;
                let (instance, _) = request.dependencies.iter().find_map(|dependency| state.services.server(dependency))?;
                Some((instance, super::borrowed(&request.work)?))
            }),
            Self::Resource(_) => None,
        }
    }

    pub(super) fn protection<'state>(&'state self, state: &'state Snapshot) -> Option<&'state Address> {
        let own = if let Self::Resource(owner) = self { state.protection(owner) } else { None };
        own.or_else(|| {
            let (instance, name) = self.home(state)?;
            owners(state, instance, name).find_map(|owner| state.protection(owner)).or_else(|| server_protection(state, instance))
        })
    }
}

pub(super) fn server_protection<'state>(state: &'state Snapshot, instance: &Name) -> Option<&'state Address> {
    let server = &state.services.address(instance);
    state.protections(server).find(|held| server.contains(held))
}

pub(super) fn databases(state: &Snapshot, instance: &RecordedName) -> BTreeSet<Database> {
    let server = state.services.address(instance);
    let shares = state.services.instances.get(instance).and_then(|held| held.ownership.as_deref()).into_iter().flat_map(|held| held.shares.keys()).map(String::as_str);
    let borrowed = state.records.values().flat_map(Record::live).filter(|request| request.dependencies.contains(&server)).filter_map(|request| super::borrowed(&request.work));
    let named = shares.chain(borrowed).map(|name| Database { instance: instance.clone(), name: name.to_owned() });
    named.chain([Database::key_value(instance.clone())]).collect()
}

fn owners<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let ownership = state.services.instances.get(instance).and_then(|held| held.ownership.as_deref());
    let owned = ownership.into_iter().flat_map(move |held| {
        let whole = matches!(held.engine, Engine::KeyValue(_));
        held.shares.iter().filter(move |(object, _)| whole || *object == name).map(|(_, owner)| owner)
    });
    owned.chain(super::readers(state, instance, name))
}

fn refused(source: &Source, archive: &ArchiveId, reason: impl Into<Cow<'static, str>>) -> DeploymentError {
    DeploymentError::from(RemovalError::refused(reason)).during(format!("remove archive {archive} of `{source}`"))
}
