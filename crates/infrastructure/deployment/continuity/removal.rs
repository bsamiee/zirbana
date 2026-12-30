use core::fmt;
use std::borrow::Cow;
use std::error::Report;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind};
use zirbana_backup::{ArchiveId, Defect, Expiry, Hold, Problem, Repository, RepositoryError, Subject, Unread};

use super::{Archives, Selector, data, lost_machine, recovery, sanitized};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::definition::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::retirement::{RemovalError, protected};
use crate::state::Snapshot;
use crate::state::record::Engine;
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

    fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Sanitized(owner) => sanitized::subject(owner),
            Self::Original(Selector::Database(database)) => database.subject(),
            Self::Original(Selector::Resource(address)) => data::archived_subject(state, address),
        }
    }

    fn scope(&self, state: &Snapshot) -> zirbana_state::Scope {
        let scope = zirbana_state::Scope::default();
        let (instance, name) = match self {
            Self::Sanitized(owner) => return scope.reading([owner]),
            Self::Original(Selector::Database(database)) => (&database.instance.0, Cow::Borrowed(database.name.as_str())),
            Self::Original(Selector::Resource(address)) => {
                let Some((instance, name)) = bucket(state, address) else { return scope.reading([address]) };
                (instance, Cow::Borrowed(name))
            }
        };
        scope.reading([state.services.address(instance)]).reading(owners(state, instance, &name))
    }
}

#[derive(Debug, Serialize, JsonSchema)]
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

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, source: &Source, archive: &ArchiveId) -> Result<Removal, DeploymentError> {
    let stores = Archives::every(run, document, environment, host, &Scope::Prune).await?;
    run.bounded(async || {
        let mut refusal = None;
        for archives in &stores {
            let state = archives.operator.state().await?;
            let planning = async { archives.removal(&archives.deletion(source.folder()).await?, &state, source, archive).await };
            match planning.await {
                Ok(Some(removal)) => return Ok(removal),
                Ok(None) => {
                    refusal.get_or_insert_with(|| RepositoryError::Archive { subject: source.subject(&state), id: archive.id, problem: Problem::Missing }.into());
                }
                Err(refused) => refusal = Some(refused),
            }
        }
        Err(refusal.unwrap_or_else(|| refused(source, archive, "the environment has no archive store")))
    })
    .await
}

impl Removal {
    pub async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Removed, DeploymentError> {
        let Self { backend, environment, store, source, archive, .. } = &self;
        (document.backend == *backend).ok_or_else(|| refused(source, archive, "the definition names another backend than its plan. Plan its removal again"))?;
        let archives = Archives::reviewed(Archives::every(run, document, environment, host, &Scope::Prune).await?, environment, store)?;
        let state = run.bounded(async || archives.operator.state().await).await?;
        let scope = source.scope(&state);
        let deletion = run.bounded(async || archives.deletion(source.folder()).await).await?;
        let removing = archives.operator.overlapping(run, scope, format!("backup remove {environment}"), async |review| {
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
        let forgotten = DeploymentError::contained(archives.forget_empty(run, format_args!("backup remove {environment}")).await)?.unwrap_or_else(|error| {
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
        let (version, bytes, hold, captured, digest, former) = match repository.find(&subject, archive).await {
            Ok(None) => return Ok(None),
            Ok(Some(read)) => {
                let former = if let Expiry::At(end) = read.expiry { Some(end) } else { None };
                (read.version, Some(read.bytes), read.hold, Some(read.captured), Some(hex::encode(read.sha256)), former)
            }
            Err(RepositoryError::Unread(unread)) => match *unread {
                Unread { version, defect: Defect::Malformed { bytes, hold, .. }, .. } => (version, Some(bytes), hold, None, None, None),
                Unread { version, defect: Defect::Undescribed { .. }, .. } => (version, None, None, None, None, None),
            },
            Err(error) => return Err(error.into()),
        };
        let is_awaited = match source {
            Source::Sanitized(_) => false,
            Source::Original(source) => {
                let awaited = lost_machine::Awaited::of(state);
                let is_pinned = awaited.iter().any(|(data, awaited)| source.selects(data) && awaited.source.archive().is_some_and(|awaited| archive.selects(awaited)));
                is_pinned || recovery::Open::of(state).is_some_and(|open| open.reserves(source, archive))
            }
        };
        let current = ArchiveId { id: archive.id, version };
        let reserved = is_awaited || repository.is_reserved(&subject, &current).await?;
        (!reserved).then_some(()).ok_or_else(|| refused(source, archive, "a restore or machine recovery needs it"))?;
        let protected_address = match source {
            Source::Sanitized(_) => None,
            Source::Original(Selector::Database(database)) => protection(state, &database.instance, &database.name),
            Source::Original(Selector::Resource(owner)) => resource_protection(state, owner),
        };
        let now = Timestamp::now();
        let former = former.filter(|end| *end > now).map(|end| format!("the restore keeps the former contents until {end}"));
        let kept = protected_address.map(protected).or(former).or_else(|| match hold.filter(|hold| hold.is_active(now))? {
            Hold::Until(end) => Some(format!("a lock keeps it until {end}")),
            Hold::Indefinite => Some("a hold without an end keeps it. Lift that hold in the bucket first".to_owned()),
        });
        kept.map_or(Ok(()), |reason| Err(refused(source, archive, reason)))?;
        let (backend, environment, store) = (self.operator.document.backend.clone(), self.named.id.name().clone(), self.policy.store.clone().into());
        Ok(Some(Removal { backend, environment, store, source: source.clone(), subject, archive: current, bytes, digest, captured }))
    }
}

// --- [PROTECTION]

fn bucket<'state>(state: &'state Snapshot, owner: &Address) -> Option<(&'state Name, &'state str)> {
    let Kind::Bucket = owner.kind() else { return None };
    state.services.home(owner).or_else(|| {
        let request = state.record(owner)?.current.as_ref()?;
        let name = super::borrowed(&request.work)?;
        let (instance, _) = request.dependencies.iter().find_map(|dependency| state.services.server(dependency))?;
        Some((instance, name))
    })
}

pub(super) fn resource_protection<'state>(state: &'state Snapshot, owner: &Address) -> Option<&'state Address> {
    state.protection(owner).or_else(|| {
        let (instance, name) = bucket(state, owner)?;
        protection(state, instance, name)
    })
}

pub(super) fn protection<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> Option<&'state Address> {
    let server = &state.services.address(instance);
    owners(state, instance, name).find_map(|owner| state.protection(owner)).or_else(|| state.protections(server).find(|held| server.contains(held)))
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
