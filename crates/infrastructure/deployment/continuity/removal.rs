use core::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::Address;
use zirbana_backup::{Hold, Repository, RepositoryError};

use super::{Database, storage};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::retirement::{RemovalError, protected};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Removal {
    backend: Name,
    pub(crate) environment: Name,
    store: Store,
    database: Database,
    archive: Uuid,
    version: Option<String>,
    bytes: u64,
    captured: Option<Timestamp>,
}

impl fmt::Display for Removal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { store, database, archive, bytes, captured, .. } = self;
        write!(out, "Delete archive {archive} of `{database}` from {store}, {}, ", bytesize::ByteSize(*bytes))?;
        match captured {
            Some(captured) => writeln!(out, "captured {captured}"),
            None => writeln!(out, "which cannot be read"),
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
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
    run.bounded(async || {
        let (_, found) = found(&operator, named, &operator.state().await?, database, archive).await?;
        Ok(found.ok_or_else(|| RepositoryError::Missing { subject: database.subject(), id: archive })?)
    })
    .await
}

impl Removal {
    pub async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Removed, DeploymentError> {
        let named = crate::plan::environment(document, &self.environment)?;
        let is_declared = document.backend == self.backend && named.backup.as_ref().is_some_and(|backups| backups.store == self.store);
        is_declared.ok_or_else(|| refused(self.archive, "the definition no longer names the backend and backup store of its plan"))?;
        let operator = Operator::open(run, document, Some(named), host, Scope::Backup).await?;
        let state = run.bounded(async || operator.state().await).await?;
        let database = owner(&state, &self.database).cloned().unwrap_or_else(|| state.services.address(&self.database.instance));
        let removing = operator.claimed(run, zirbana_state::Scope::default().reading([database]), format!("backup remove {}", self.environment), async |claim| {
            run.bounded(async || {
                let (storage, found) = found(&operator, named, &claim.state(), &self.database, self.archive).await?;
                let was_absent = found.is_none();
                if let Some(found) = found {
                    (found == self).ok_or_else(|| refused(self.archive, "it is another one than its plan shows"))?;
                    claim.require_current().await?;
                    storage.remove(&self.database.subject(), self.archive, self.version.as_deref()).await?;
                }
                Ok(Removed { database: self.database.clone(), archive: self.archive, was_absent })
            })
            .await
        });
        removing.await
    }
}

async fn found(operator: &Operator<'_>, named: &Environment, state: &Snapshot, database: &Database, archive: Uuid) -> Result<(Repository, Option<Removal>), DeploymentError> {
    let (store, storage) = storage(operator, named).await?;
    let stored = match storage.find(&database.subject(), archive).await {
        Err(RepositoryError::Unread(unread)) => Some((unread.version, unread.bytes, unread.hold, None)),
        read => read?.map(|read| (read.version, read.bytes, read.hold, Some(read.captured))),
    };
    let Some((version, bytes, hold, captured)) = stored else { return Ok((storage, None)) };
    owner(state, database).and_then(|owner| state.protection(owner)).map_or(Ok(()), |held| Err(RemovalError::refused(protected(held))))?;
    match hold.filter(|hold| hold.is_active(Timestamp::now())) {
        Some(Hold::Until(end)) => Err(refused(archive, format!("a lock keeps it until {end}"))),
        Some(Hold::Indefinite) => Err(refused(archive, "a lock without an end keeps it")),
        None => {
            let (backend, environment) = (operator.document.backend.clone(), named.id.name().clone());
            Ok((storage, Some(Removal { backend, environment, store: store.clone(), database: database.clone(), archive, version, bytes, captured })))
        }
    }
}

fn owner<'state>(state: &'state Snapshot, database: &Database) -> Option<&'state Address> {
    state.services.instances.get(&database.instance)?.ownership.as_ref()?.shares.get(&database.name)
}

fn refused(archive: Uuid, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: format!("archive {archive}"), reason: reason.into() } }
