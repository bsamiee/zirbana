use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_document::application::ROOT_KEY;
use zirbana_document::category::{Served, Slot};
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::literal;
use zirbana_document::names::Name;
use zirbana_document::provider::{Form, doppler};
use zirbana_document::secret::Secret;
use zirbana_plan::services::form;
use zirbana_state::bucket::legacy::ImportStatus;
use zirbana_state::environment::{Allocation, ClaimStore, DeploymentIdentity, Snapshot, StateBasis};
use zirbana_state::error::StateFailure;
use zirbana_state::journal::{Journal, OperationOutcome};
use zirbana_state::record::Ownership;
use zirbana_state::unit::{Holder, Revision, Scope};
use zirbana_vendors::VendorsError;
use zirbana_vendors::doppler::{Config, Secrets};

use crate::DeploymentError;
use crate::host::{Host, Run, store};
use crate::remote::environment_store;

mod receipts;
mod repair;

pub use repair::{Adopted, RepairReport, adopt, repair};

// --- [STATE] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Inspection {
    pub backend: Name,
    pub environment: Name,
    pub state: State,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum State {
    Recorded(Box<Recorded>),
    Absent { holder: Option<Holder> },
    OtherLayout { bucket: String, object: String },
}

#[derive(Debug, Serialize)]
pub struct Recorded {
    pub basis: StateBasis,
    pub holder: Option<Holder>,
    pub revisions: Vec<Revision>,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    pub servers: BTreeMap<Name, Allocation>,
    pub hosts: BTreeMap<Name, String>,
    pub volumes: BTreeMap<Name, Name>,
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

impl Recorded {
    fn from_state(state: Snapshot, revisions: Vec<Revision>, holder: Option<Holder>) -> Result<Self, StateFailure> {
        let basis = state.basis()?;
        let journal = state.journal().clone();
        let (pending, applied) = (state.pending().cloned(), state.applied().cloned());
        let Snapshot { servers, hosts, volumes, record, .. } = state;
        let instances = record
            .instances
            .into_iter()
            .map(|(name, instance)| {
                let (ports, system_identifier, volume_created_at, ownership) = (instance.ports, instance.system_identifier, instance.volume_created_at, instance.ownership);
                (name, Instance { ports, system_identifier, volume_created_at, ownership })
            })
            .collect();
        Ok(Self { basis, holder, revisions, pending, applied, servers, hosts, volumes, instances, journal })
    }
}

impl fmt::Display for Inspection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "State of {}.{}", self.backend, self.environment)?;
        let (recorded, holder) = match &self.state {
            State::Absent { holder } => (None, holder),
            State::Recorded(recorded) => (Some(recorded.as_ref()), &recorded.holder),
            State::OtherLayout { bucket, object } => return writeln!(out, "Another state layout holds `{object}` in `{bucket}`"),
        };
        holder.iter().try_for_each(|held| writeln!(out, "Held by {} on {} since {} for `{}`", held.user, held.host, held.started, held.command))?;
        let Some(recorded) = recorded else { return writeln!(out, "No recorded state") };
        writeln!(out, "State basis {}", recorded.basis)?;
        for (label, identity) in [("Pending", &recorded.pending), ("Applied", &recorded.applied)] {
            identity.iter().try_for_each(|value| writeln!(out, "{label} release {} ({})", value.revision, value.fingerprint))?;
        }
        recorded.revisions.iter().try_for_each(|revision| writeln!(out, "Committed revision {revision}"))?;
        for (name, allocation) in &recorded.servers {
            writeln!(out, "Machine {name} provider allocation {}", allocation.id.as_deref().unwrap_or("pending"))?;
        }
        recorded.hosts.keys().try_for_each(|name| writeln!(out, "Machine {name} has a recorded SSH identity"))?;
        recorded.volumes.iter().try_for_each(|(instance, machine)| writeln!(out, "Instance {instance} on {machine}"))?;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn inspect(run: &mut Run, document: &Document, host: &Host, environment: &Name) -> Result<Inspection, DeploymentError> {
    run.bounded(async || {
        let storage = stored(document, host, environment).await?;
        let state = match storage.inspect(environment).await {
            Ok(zirbana_state::environment::Inspection { state: Some(state), revisions, holder }) => State::Recorded(Box::new(Recorded::from_state(state, revisions, holder)?)),
            Ok(zirbana_state::environment::Inspection { state: None, holder, .. }) => State::Absent { holder },
            Err(StateFailure::Occupied { bucket, object }) => State::OtherLayout { bucket, object },
            Err(error) => return Err(error.into()),
        };
        Ok(Inspection { backend: document.backend.clone(), environment: environment.clone(), state })
    })
    .await
}

pub async fn import(run: &mut Run, document: &Document, host: &Host, environment: &Name) -> Result<ImportStatus, DeploymentError> {
    let owner = host.claimant(format_args!("state import {environment}"))?;
    run.bounded(async || match stored(document, host, environment).await? {
        ClaimStore::Bucket { store, root } => Ok(store.import_legacy(&Scope::Environment(environment.clone()), &root, &owner).await?),
        ClaimStore::File { .. } => Err(DeploymentError::FileState { backend: document.backend.clone() }),
    })
    .await
}

async fn stored(document: &Document, host: &Host, environment: &Name) -> Result<ClaimStore, DeploymentError> {
    environment_store(document, host, &state_inputs(document, host, environment).await?).await
}

async fn state_inputs(document: &Document, host: &Host, environment: &Name) -> Result<Secrets, DeploymentError> {
    let empty = || Secrets { names: BTreeMap::new(), docker_auth_config: None };
    match document.state.as_ref() {
        None => Ok(empty()),
        Some(_) => {
            let named = document.environment(environment);
            let managed = match named {
                Some(named) => matches!(form(document, named, Served::Slot(Slot::SecretStore)), Some(Form::DopplerProject)),
                None => document.forms.iter().any(|candidate| matches!(candidate, Form::DopplerProject)),
            };
            let config = named.map_or(environment, Environment::secret_configuration);
            let root = std::env::var(ROOT_KEY).ok().filter(|value| !value.trim().is_empty());
            match (managed, named.is_some(), host.doppler_token.as_ref(), root) {
                (true, _, Some(token), _) | (false, false, Some(token), None) => {
                    Config { project: document.backend.clone(), name: config.clone() }.download(token).await.map_err(Into::into)
                }
                (true, _, None, _) => Err(VendorsError::MissingCredential {
                    target: format!("Doppler project {}, config {config}", document.backend),
                    credential: Secret::Named(literal!(VariableName, doppler::TOKEN)),
                }
                .into()),
                (false, _, _, Some(root)) => Ok(Secrets { names: BTreeMap::from([(ROOT_KEY.to_owned(), root.into())]), docker_auth_config: None }),
                (false, _, _, None) => Ok(empty()),
            }
        }
    }
}

pub async fn unlock(run: &mut Run, document: &Document, host: &Host, unit: &Scope) -> Result<Option<Holder>, DeploymentError> {
    let state = document.state.as_ref().ok_or_else(|| DeploymentError::FileState { backend: document.backend.clone() })?;
    run.bounded(async || {
        let names = match unit {
            Scope::Environment(environment) => state_inputs(document, host, environment).await?.names,
            Scope::Account | Scope::App(_) | Scope::Machine(_) => BTreeMap::new(),
        };
        Ok(store(&document.backend, state, &names).await?.unlock(unit.clone()).await?)
    }).await
}
