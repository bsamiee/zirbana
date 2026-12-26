use core::fmt;
use std::borrow::Cow;

use futures::future::OptionFuture;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Origin};
use zirbana_backup::{Defect, Hold, Repository, RepositoryError, Subject};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::record::Request;

use super::{Archives, Database, data, lost_machine, service_restore};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::changes::origin;
use crate::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::record::InstanceRecord;
use crate::retirement::{RemovalError, protected};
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
pub enum Source {
    Database(Database),
    Resource(Address),
}

impl Source {
    fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Database(database) => database.subject(),
            Self::Resource(address) => data::subject(&data::archived_owner(state, address)),
        }
    }

    fn owner(&self, state: &Snapshot) -> Address {
        match self {
            Self::Database(database) => owner(state, database).cloned().unwrap_or_else(|| state.services.address(&database.instance)),
            Self::Resource(address) => data::current_owner(state, address),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub source: Source,
    pub archive: Uuid,
    pub version: Option<String>,
    pub was_absent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marker_failure: Option<String>,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { source, archive, version, was_absent, marker_failure } = self;
        writeln!(out, "Archive {} of `{source}` {}", super::archive_id(*archive, version.as_deref()), if *was_absent { "was already absent" } else { "is deleted" })?;
        marker_failure.iter().try_for_each(|error| writeln!(out, "Could not finish the archive markers: {error}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, source: &Source, archive: Uuid, version: Option<&str>) -> Result<Removal, DeploymentError> {
    let archives = Archives::open_for(run, document, environment, host, Scope::Prune).await?;
    run.bounded(async || {
        let state = archives.operator.state().await?;
        let found = archives.removal(&archives.deletion().await?, &state, source, archive, version).await?;
        Ok(found.ok_or_else(|| RepositoryError::Missing { subject: source.subject(&state), id: archive })?)
    })
    .await
}

impl Removal {
    pub async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Removed, DeploymentError> {
        let Self { backend, environment, store, source, archive, version, .. } = &self;
        let named = crate::plan::environment(document, environment)?;
        let is_declared = document.backend == *backend && named.backup.as_ref().is_some_and(|declared| *store == declared.store.clone().into());
        is_declared.ok_or_else(|| refused(source, *archive, "the definition names another backend or backup store than its plan. Plan its removal again"))?;
        let archives = Archives::open_for(run, document, environment, host, Scope::Prune).await?;
        let state = run.bounded(async || archives.operator.state().await).await?;
        let read = source.owner(&state);
        let deletion = run.bounded(async || archives.deletion().await).await?;
        let removing = archives.operator.reviewed(run, zirbana_state::Scope::default().reading([read]), format!("backup remove {environment}"), async |review| {
            run.bounded(async || {
                let found = archives.removal(&deletion, &review.state(), source, *archive, version.as_deref()).await?;
                let removed = OptionFuture::from(found.map(async |standing| {
                    (standing == self).ok_or_else(|| refused(source, *archive, "it is another one than its plan shows. Plan its removal again"))?;
                    review.accept().await?;
                    Ok::<_, DeploymentError>(deletion.remove(&standing.subject, *archive, version.as_deref()).await?)
                }));
                let outcome = removed.await.transpose()?;
                let marker_failure = outcome.as_ref().and_then(Option::as_ref).map(ToString::to_string);
                Ok(Removed { source: source.clone(), archive: *archive, version: version.clone(), was_absent: outcome.is_none(), marker_failure })
            })
            .await
        });
        removing.await
    }
}

impl Archives<'_> {
    async fn removal(&self, repository: &Repository, state: &Snapshot, source: &Source, archive: Uuid, version: Option<&str>) -> Result<Option<Removal>, DeploymentError> {
        let subject = source.subject(state);
        let owner = source.owner(state);
        let pins = lost_machine::pins(state)?;
        let pinned = match source {
            Source::Database(database) => pins.databases.get(database),
            Source::Resource(address) => {
                let reused = *address != owner && crate::plan::placement(self.operator.document, self.named, &state.native())?.dependencies.declares(address);
                (!reused && matches!(owner.kind(), Kind::Volume | Kind::Bucket) && data::covered(state, &owner))
                    .then_some(())
                    .ok_or_else(|| refused(source, archive, "choose the current address of an archived bucket or standalone volume"))?;
                pins.resources.get(&owner)
            }
        };
        let (version, bytes, hold, captured, digest, former) = match repository.find_version(&subject, archive, version).await {
            Ok(None) => return Ok(None),
            Ok(Some(read)) => {
                let former = data::former_until(&read);
                (read.version, Some(read.bytes), read.hold, Some(read.captured), Some(read.sha256), former)
            }
            Err(RepositoryError::Unread(unread)) => match unread.defect {
                Defect::Field { version: unread_version, bytes, hold, .. } => (unread_version, Some(bytes), hold, None, None, None),
                Defect::Undescribed { .. } => (version.map(str::to_owned), None, None, None, None, None),
            },
            Err(error) => return Err(error.into()),
        };
        let pending = match source {
            Source::Database(database) => service_restore::reserved(state, database, archive, version.as_deref())?,
            Source::Resource(_) => data::reserved(state, &owner, archive, version.as_deref())?,
        };
        let reserved = pending
            || pinned.is_some_and(|pin| pin.id == archive && (pin.version.is_none() || version.is_none() || pin.version == version))
            || repository.reserved(&subject, archive, version.as_deref()).await?;
        (!reserved).then_some(()).ok_or_else(|| refused(source, archive, "a restore or machine recovery needs it"))?;
        let protected_address = match source {
            Source::Database(database) => protection(state, database),
            Source::Resource(_) => state.protection(&owner),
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

pub(super) fn protection<'state>(state: &'state Snapshot, database: &Database) -> Option<&'state Address> {
    let server = &state.services.address(&database.instance);
    let is_whole = state.services.stored(&database.instance).and_then(InstanceRecord::ownership).is_ok_and(|held| held.engine != ServiceEngine::Postgres);
    let covering = |held: &&Address| is_whole || server.contains(held);
    owner(state, database).and_then(|owner| state.protection(owner)).or_else(|| state.protections(server).find(covering))
}

fn owner<'state>(state: &'state Snapshot, Database { instance, name }: &Database) -> Option<&'state Address> {
    let (server, existing) = (state.services.address(instance), Some(Origin::Existing(name.clone())));
    let is_read = |request: &Request<Address>| request.dependencies.contains(&server) && origin(&request.work) == existing;
    let owned = state.services.instances.get(instance).and_then(|held| held.ownership.as_ref()?.shares.get(name));
    owned.or_else(|| state.records.iter().find(|(_, record)| record.live().any(is_read)).map(|(address, _)| address))
}

fn refused(source: &Source, archive: Uuid, reason: impl Into<Cow<'static, str>>) -> DeploymentError {
    DeploymentError::from(RemovalError::refused(reason)).during(format!("remove archive {archive} of `{source}`"))
}
