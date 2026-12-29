use core::fmt;
use std::borrow::Cow;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Origin};
use zirbana_backup::{Defect, Expiry, Hold, Repository, RepositoryError, Subject, Unread};

use super::{ArchiveId, Archives, Folder, Selector, data, lost_machine, recovery, sanitized};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::changes::origin;
use crate::definition::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::retirement::{RemovalError, protected};
use crate::services::valkey;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Removal {
    backend: Name,
    pub(crate) environment: Name,
    store: Withheld<Store>,
    source: Source,
    subject: Subject,
    archive: Uuid,
    version: Option<String>,
    bytes: Option<u64>,
    digest: Option<String>,
    #[schemars(with = "Option<String>")]
    captured: Option<Timestamp>,
}

impl fmt::Display for Removal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { store, source, archive, version, bytes, captured, .. } = self;
        write!(out, "Delete archive {} of `{source}` from {store}, ", super::archive_id(*archive, version.as_deref()))?;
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
    const fn folder(&self) -> Folder {
        match self {
            Self::Sanitized(_) => Folder::Sanitized,
            Self::Original(_) => Folder::Backups,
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
            Self::Sanitized(_) => return scope,
            Self::Original(Selector::Database(database)) => (&database.instance, Cow::Borrowed(database.name.as_str())),
            Self::Original(Selector::Resource(address)) => {
                let Some(bucket) = bucket(state, address) else { return scope.reading([address]) };
                bucket
            }
        };
        scope.reading([state.services.address(instance)]).reading(owners(state, instance, &name))
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub source: Source,
    pub archive: Uuid,
    pub version: Option<String>,
    pub was_absent: bool,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { source, archive, version, was_absent } = self;
        writeln!(out, "Archive {} of `{source}` {}", super::archive_id(*archive, version.as_deref()), if *was_absent { "was already absent" } else { "is deleted" })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REMOVAL]

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, source: &Source, archive: Uuid, version: Option<&str>) -> Result<Removal, DeploymentError> {
    let archives = Archives::open_for(run, document, environment, host, Scope::Prune).await?;
    run.bounded(async || {
        let state = archives.operator.state().await?;
        let repository = archives.deletion(source.folder()).await?;
        let plan = archives.removal(&repository, &state, source, archive, version).await?;
        Ok(plan.ok_or_else(|| RepositoryError::Missing { subject: source.subject(&state), id: archive })?)
    })
    .await
}

impl Removal {
    pub async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Removed, DeploymentError> {
        let Self { backend, environment, store, source, archive, version, .. } = &self;
        let named = crate::definition::target::environment(document, environment)?;
        let is_declared = document.backend == *backend && named.backup.as_ref().is_some_and(|declared| *store == declared.store.clone().into());
        is_declared.ok_or_else(|| refused(source, *archive, "the definition names another backend or backup store than its plan. Plan its removal again"))?;
        let archives = Archives::open_for(run, document, environment, host, Scope::Prune).await?;
        let state = run.bounded(async || archives.operator.state().await).await?;
        let scope = source.scope(&state);
        let deletion = run.bounded(async || archives.deletion(source.folder()).await).await?;
        let removing = archives.operator.overlapping(run, scope, format!("backup remove {environment}"), async |review| {
            run.bounded(async || {
                let current = archives.removal(&deletion, &review.state(), source, *archive, version.as_deref()).await?;
                current
                    .as_ref()
                    .map_or_else(|| source.subject(&review.state()) == self.subject, |current| *current == self)
                    .ok_or_else(|| refused(source, *archive, "the archive changed after review. Plan its removal again"))?;
                review.accept().await?;
                if current.is_some() {
                    deletion.remove(&self.subject, *archive, version.as_deref()).await?;
                }
                Ok(Removed { source: source.clone(), archive: *archive, version: version.clone(), was_absent: current.is_none() })
            })
            .await
        });
        removing.await
    }
}

impl Archives<'_> {
    async fn removal(&self, repository: &Repository, state: &Snapshot, source: &Source, archive: Uuid, version: Option<&str>) -> Result<Option<Removal>, DeploymentError> {
        let subject = source.subject(state);
        if let Source::Original(Selector::Resource(owner)) = source {
            (matches!(owner.kind(), Kind::Volume | Kind::Bucket) && data::covered(state, owner))
                .ok_or_else(|| refused(source, archive, "choose the current address of an archived bucket or standalone volume"))?;
        }
        let selected = ArchiveId::Exact { id: archive, version: version.map(str::to_owned) };
        let (version, bytes, hold, captured, digest, former) = match repository.find(&subject, archive, version).await {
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
                let pins = lost_machine::pins(state)?;
                let is_pinned = pins.iter().any(|(data, pin)| source.selects(data) && selected.matches(pin.archive.id, pin.archive.version.as_deref()));
                is_pinned || recovery::is_reserved(state, source, &selected)?
            }
        };
        let reserved = is_awaited || repository.is_reserved(&subject, archive, version.as_deref()).await?;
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
        let (backend, environment, store) = (self.operator.document.backend.clone(), self.named.id.name().clone(), self.store.clone().into());
        Ok(Some(Removal { backend, environment, store, source: source.clone(), subject, archive, version, bytes, digest, captured }))
    }
}

// --- [PROTECTION]

fn bucket<'state>(state: &'state Snapshot, owner: &Address) -> Option<(&'state Name, Cow<'state, str>)> {
    let Kind::Bucket = owner.kind() else { return None };
    state.services.home(owner).map(|(instance, name)| (instance, Cow::Borrowed(name))).or_else(|| {
        let request = state.record(owner)?.current.as_ref()?;
        let Origin::Existing(name) = origin(&request.work)? else { return None };
        let (instance, _) = request.dependencies.iter().find_map(|dependency| state.services.server(dependency))?;
        Some((instance, Cow::Owned(name)))
    })
}

pub(super) fn resource_protection<'state>(state: &'state Snapshot, owner: &Address) -> Option<&'state Address> {
    state.protection(owner).or_else(|| {
        let (instance, name) = bucket(state, owner)?;
        protection(state, instance, &name)
    })
}

pub(super) fn protection<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> Option<&'state Address> {
    let server = &state.services.address(instance);
    owners(state, instance, name).find_map(|owner| state.protection(owner)).or_else(|| state.protections(server).find(|held| server.contains(held)))
}

fn owners<'state>(state: &'state Snapshot, instance: &Name, name: &str) -> impl Iterator<Item = &'state Address> {
    let ownership = state.services.instances.get(instance).and_then(|held| held.ownership.as_deref());
    let owned = ownership.into_iter().flat_map(move |held| {
        let whole = valkey::software(held.engine).is_some();
        held.shares.iter().filter(move |(object, _)| whole || *object == name).map(|(_, owner)| owner)
    });
    owned.chain(super::readers(state, instance, name))
}

fn refused(source: &Source, archive: Uuid, reason: impl Into<Cow<'static, str>>) -> DeploymentError {
    DeploymentError::from(RemovalError::refused(reason)).during(format!("remove archive {archive} of `{source}`"))
}
