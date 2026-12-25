use core::fmt;
use std::borrow::Cow;

use futures::future::OptionFuture;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Origin};
use zirbana_backup::{Defect, Hold, RepositoryError};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::record::Request;

use super::{Archives, Database};
use crate::DeploymentError;
use crate::changes::origin;
use crate::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::record::InstanceRecord;
use crate::retirement::{RemovalError, protected};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Removal {
    backend: Name,
    pub(crate) environment: Name,
    store: Withheld<Store>,
    database: Database,
    archive: Uuid,
    version: Option<String>,
    bytes: Option<u64>,
    captured: Option<Timestamp>,
}

impl fmt::Display for Removal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { store, database, archive, bytes, captured, .. } = self;
        write!(out, "Delete archive {archive} of `{database}` from {store}, ")?;
        match (bytes.map(bytesize::ByteSize), captured) {
            (Some(size), Some(captured)) => writeln!(out, "{size}, captured {captured}"),
            (Some(size), None) => writeln!(out, "{size}, which cannot be read"),
            (None, _) => writeln!(out, "which the store refuses to describe. Its content can be whole, and a lock on it is not shown"),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub database: Database,
    pub archive: Uuid,
    pub was_absent: bool,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { database, archive, was_absent } = self;
        writeln!(out, "Archive {archive} of `{database}` {}", if *was_absent { "was already absent" } else { "is deleted" })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, database: &Database, archive: Uuid) -> Result<Removal, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    run.bounded(async || {
        let found = archives.removal(&archives.operator.state().await?, database, archive).await?;
        Ok(found.ok_or_else(|| RepositoryError::Missing { subject: database.subject(), id: archive })?)
    })
    .await
}

impl Removal {
    pub async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Removed, DeploymentError> {
        let Self { backend, environment, store, database, archive, version, .. } = &self;
        let named = crate::plan::environment(document, environment)?;
        let is_declared = document.backend == *backend && named.backup.as_ref().is_some_and(|declared| *store == declared.store.clone().into());
        is_declared.ok_or_else(|| refused(database, *archive, "the definition names another backend or backup store than its plan. Plan its removal again"))?;
        let archives = Archives::open(run, document, environment, host).await?;
        let state = run.bounded(async || archives.operator.state().await).await?;
        let read = owner(&state, database).cloned().unwrap_or_else(|| state.services.address(&database.instance));
        let removing = archives.operator.claimed(run, zirbana_state::Scope::default().reading([read]), format!("backup remove {environment}"), async |claim| {
            run.bounded(async || {
                let found = archives.removal(&claim.state(), database, *archive).await?;
                let removed = OptionFuture::from(found.map(async |standing| {
                    (standing == self).ok_or_else(|| refused(database, *archive, "it is another one than its plan shows. Plan its removal again"))?;
                    claim.require_current().await?;
                    Ok::<_, DeploymentError>(archives.repository().await?.remove(&database.subject(), *archive, version.as_deref()).await?)
                }));
                let was_absent = removed.await.transpose()?.is_none();
                Ok(Removed { database: database.clone(), archive: *archive, was_absent })
            })
            .await
        });
        removing.await
    }
}

impl Archives<'_> {
    async fn removal(&self, state: &Snapshot, database: &Database, archive: Uuid) -> Result<Option<Removal>, DeploymentError> {
        let (version, bytes, hold, captured) = match self.repository().await?.find(&database.subject(), archive).await {
            Ok(None) => return Ok(None),
            Ok(Some(read)) => (read.version, Some(read.bytes), read.hold, Some(read.captured)),
            Err(RepositoryError::Unread(unread)) => match unread.defect {
                Defect::Field { version, bytes, hold, .. } => (version, Some(bytes), hold, None),
                Defect::Undescribed { .. } => (None, None, None, None),
            },
            Err(source) => return Err(source.into()),
        };
        let kept = protection(state, database).map(protected).or_else(|| match hold.filter(|hold| hold.is_active(Timestamp::now()))? {
            Hold::Until(end) => Some(format!("a lock keeps it until {end}")),
            Hold::Indefinite => Some("a hold without an end keeps it. Lift that hold in the bucket first".to_owned()),
        });
        kept.map_or(Ok(()), |reason| Err(refused(database, archive, reason)))?;
        let (backend, environment, store) = (self.operator.document.backend.clone(), self.named.id.name().clone(), self.store.clone().into());
        Ok(Some(Removal { backend, environment, store, database: database.clone(), archive, version, bytes, captured }))
    }
}

fn protection<'state>(state: &'state Snapshot, database: &Database) -> Option<&'state Address> {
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

fn refused(database: &Database, archive: Uuid, reason: impl Into<Cow<'static, str>>) -> DeploymentError {
    DeploymentError::from(RemovalError::refused(reason)).during(format!("remove archive {archive} of `{database}`"))
}
