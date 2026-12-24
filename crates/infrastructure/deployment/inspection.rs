use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana_placement::services::hosted_service;
use zirbana_provisioning::record::Record;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Holder, StateFailure};

use crate::DeploymentError;
use crate::accounts::credentials::{DOPPLER_TOKEN, ROOT_KEY, Secret};
use crate::accounts::{AccountError, Secrets};
use crate::apply::environment_store;
use crate::host::{Host, Run, store};
use crate::journal::{Journal, OperationOutcome};
use crate::record::{Deployed, Ownership};
use crate::state::{ClaimStore, DeploymentIdentity, OBJECT, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod receipts;
mod repair;

pub use repair::{Adoption, RepairReport, adopt, repair};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Inspection {
    pub backend: Name,
    pub environment: Name,
    pub state: State,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum State {
    Recorded(Box<StateRecord>),
    Absent { holder: Option<Holder> },
}

#[derive(Debug, Serialize)]
pub struct StateRecord {
    pub basis: Fingerprint,
    pub holder: Option<Holder>,
    pub revisions: Vec<Revision>,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    pub resources: BTreeMap<Address, Record<Address>>,
    pub hosts: BTreeMap<Name, String>,
    pub volumes: BTreeMap<Name, Name>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub service_containers: BTreeMap<String, String>,
    pub instances: BTreeMap<Name, Instance>,
    pub journal: Journal,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    pub system_identifier: Option<u64>,
    pub volume_created_at: Option<Timestamp>,
    pub ownership: Option<Box<Ownership>>,
}

impl StateRecord {
    fn from_state(state: Snapshot, holder: Option<Holder>) -> Result<Self, StateFailure> {
        let basis = state.basis()?;
        let revisions = state.history().map(|release| release.revision).collect();
        let journal = state.journal().clone();
        let (pending, applied) = (state.pending().cloned(), state.applied().cloned());
        let resources = state.records;
        let Deployed { hosts, volumes, service_containers, record, .. } = state.contents;
        let instances = record
            .instances
            .into_iter()
            .map(|(name, instance)| {
                let (ports, system_identifier, volume_created_at, ownership) = (instance.ports, instance.system_identifier, instance.volume_created_at, instance.ownership);
                (name, Instance { ports, system_identifier, volume_created_at, ownership })
            })
            .collect();
        Ok(Self { basis, holder, revisions, pending, applied, resources, hosts, volumes, service_containers, instances, journal })
    }
}

fn object(record: &Record<Address>) -> Option<&str> { record.outputs()?.values.get(OBJECT)?.pointer("/identity/id")?.as_str() }

impl fmt::Display for Inspection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "State of {}.{}", self.backend, self.environment)?;
        let (recorded, holder) = match &self.state {
            State::Absent { holder } => (None, holder),
            State::Recorded(recorded) => (Some(recorded.as_ref()), &recorded.holder),
        };
        holder.iter().try_for_each(|held| writeln!(out, "Held by {} on {} since {} for `{}`", held.user, held.host, held.started, held.command))?;
        let Some(recorded) = recorded else { return writeln!(out, "No recorded state") };
        writeln!(out, "State basis {}", recorded.basis)?;
        for (label, identity) in [("Pending", &recorded.pending), ("Applied", &recorded.applied)] {
            identity.iter().try_for_each(|value| writeln!(out, "{label} release {} ({})", value.revision, value.fingerprint))?;
        }
        recorded.revisions.iter().try_for_each(|revision| writeln!(out, "Committed revision {revision}"))?;
        for (address, record) in &recorded.resources {
            object(record).iter().try_for_each(|id| writeln!(out, "{address} is {id}"))?;
            record.open().iter().try_for_each(|request| {
                let state = if request.receipt.is_some() { "sent" } else { "not sent" };
                writeln!(out, "{address} has request {} to {} it since {}, {state}", request.id, request.action, request.at)
            })?;
        }
        recorded.hosts.keys().try_for_each(|name| writeln!(out, "Machine {name} has a recorded SSH identity"))?;
        recorded.volumes.iter().try_for_each(|(instance, machine)| writeln!(out, "Instance {instance} on {machine}"))?;
        recorded.service_containers.iter().try_for_each(|(unit, id)| writeln!(out, "Service container {unit} uses {id}"))?;
        for (id, operation) in recorded.journal.iter().sorted_by_key(|(_, operation)| operation.at()) {
            write!(out, "{} {id} · {} · ", operation.at(), operation.request())?;
            match operation.outcome() {
                Some(OperationOutcome::Applied) => write!(out, "applied")?,
                Some(OperationOutcome::Rejected { reason }) => write!(out, "rejected ({reason})")?,
                None => write!(out, "pending")?,
            }
            writeln!(out, " · {} native receipts", operation.receipts().len())?;
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct History {
    pub environment: Name,
    pub revisions: Vec<Revision>,
}

impl fmt::Display for History {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Revision history for {}", self.environment)?;
        self.revisions.iter().try_for_each(|revision| writeln!(out, "  {revision}"))
    }
}

#[derive(Debug, Serialize)]
pub struct ClaimRemoval {
    pub environment: Name,
    pub removed: Option<Holder>,
}

impl fmt::Display for ClaimRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, removed } = self;
        match removed {
            Some(Holder { user, host, program, command, started }) =>
                writeln!(out, "claim on {environment}: removed\n  user: {user}\n  host: {host}\n  program: {program}\n  command: {command}\n  started: {started}"),
            None => writeln!(out, "claim on {environment}: absent"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn inspect(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Inspection, DeploymentError> {
    run.bounded(async || {
        let storage = stored(document, host, environment).await?;
        let state = match storage.inspect(environment).await? {
            (Some(state), holder) => State::Recorded(Box::new(StateRecord::from_state(state, holder)?)),
            (None, holder) => State::Absent { holder },
        };
        Ok(Inspection { backend: document.backend.clone(), environment: environment.clone(), state })
    })
    .await
}

pub async fn history(run: &Run, document: &Document, host: &Host, environment: &Name, limit: Option<NonZero<usize>>) -> Result<History, DeploymentError> {
    run.bounded(async || {
        let retained = stored(document, host, environment).await?.read(environment).await?;
        let revisions = retained.history().map(|release| release.revision).sorted_unstable_by(|left, right| right.cmp(left)).take(limit.map_or(usize::MAX, NonZero::get)).collect();
        Ok(History { environment: environment.clone(), revisions })
    })
    .await
}

async fn stored(document: &Document, host: &Host, environment: &Name) -> Result<ClaimStore, DeploymentError> {
    environment_store(document, host, &state_inputs(document, host, environment).await?).await
}

async fn state_inputs(document: &Document, host: &Host, environment: &Name) -> Result<Secrets, DeploymentError> {
    let empty = || Secrets { docker_auth_config: None, names: BTreeMap::new() };
    match document.state.as_ref() {
        None => Ok(empty()),
        Some(_) => {
            let named = document.environment(environment);
            let managed = match named {
                Some(named) => matches!(hosted_service(document, named, ServiceKind::SecretStore), Some(HostedService::DopplerProject {})),
                None => document.hosted.iter().any(|candidate| matches!(candidate, HostedService::DopplerProject {})),
            };
            let config = named.map_or(environment, Environment::secret_configuration);
            let root = std::env::var(ROOT_KEY).ok().filter(|value| !value.trim().is_empty());
            match (managed, named.is_some(), host.doppler_token.as_ref(), root) {
                (true, _, Some(token), _) | (false, false, Some(token), None) => Secrets::read(token, &document.backend, config).await.map_err(Into::into),
                (true, _, None, _) =>
                    Err(AccountError::MissingCredential { target: format!("Doppler project {}, config {config}", document.backend), credential: Secret::Named(literal!(VariableName, DOPPLER_TOKEN)) }
                        .into()),
                (false, _, _, Some(root)) => Ok(Secrets { docker_auth_config: None, names: BTreeMap::from([(ROOT_KEY.to_owned(), root.into())]) }),
                (false, _, _, None) => Ok(empty()),
            }
        }
    }
}

pub async fn unlock(run: &Run, document: &Document, host: &Host, environment: Name) -> Result<ClaimRemoval, DeploymentError> {
    run.bounded(async || {
        let held = state_inputs(document, host, &environment).await?;
        let storage = match &document.state {
            Some(bucket) => ClaimStore::new(store(bucket, &held.names).await?, &document.backend, None),
            None => environment_store(document, host, &held).await?,
        };
        let removed = storage.unlock(&environment).await?;
        Ok(ClaimRemoval { environment, removed })
    })
    .await
}
