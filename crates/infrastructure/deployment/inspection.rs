use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use jiff::Timestamp;
use secrecy::SecretSlice;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_placement::services::hosted_service;
use zirbana_provisioning::record::Record;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Holder, Readers, Scope, StateFailure};

use crate::DeploymentError;
use crate::accounts::credentials::{DOPPLER_TOKEN, ROOT_KEY, Secret};
use crate::accounts::{AccountError, Secrets};
use crate::host::{Host, Run};
use crate::record::{Deployed, Ownership};
use crate::state::{ClaimStore, Committed, DeploymentIdentity, OBJECT, Snapshot, state_key};

// --- [MODULES] -------------------------------------------------------------------------

mod repair;

pub use repair::{Adoption, Decision, RepairReport, adopt, decide, repair};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Inspection {
    pub backend: Name,
    pub environment: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readers: Option<Readers>,
    pub state: State,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum State {
    Recorded(Box<StateRecord>),
    Absent { holders: Vec<Holder> },
}

#[derive(Debug, Serialize)]
pub struct StateRecord {
    pub basis: Fingerprint,
    pub holders: Vec<Holder>,
    pub revisions: Vec<Committed>,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    pub resources: BTreeMap<Address, Record<Address>>,
    pub hosts: BTreeMap<Name, String>,
    pub volumes: BTreeMap<Name, Name>,
    pub instances: BTreeMap<Name, Instance>,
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
    fn from_state(state: Snapshot, holders: Vec<Holder>) -> Result<Self, StateFailure> {
        let basis = state.basis()?;
        let revisions = state.history().collect();
        let (pending, applied) = (state.pending().cloned(), state.applied().cloned());
        let resources = state.records;
        let Deployed { hosts, volumes, record, .. } = state.contents;
        let instances = record
            .instances
            .into_iter()
            .map(|(name, instance)| {
                let (ports, system_identifier, volume_created_at, ownership) = (instance.ports, instance.system_identifier, instance.volume_created_at, instance.ownership);
                (name, Instance { ports, system_identifier, volume_created_at, ownership })
            })
            .collect();
        Ok(Self { basis, holders, revisions, pending, applied, resources, hosts, volumes, instances })
    }
}

fn object(record: &Record<Address>) -> Option<&str> { record.outputs()?.values.get(OBJECT)?.pointer("/identity/id")?.as_str() }

impl fmt::Display for Inspection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "State of {}.{}", self.backend, self.environment)?;
        self.readers.iter().try_for_each(|readers| write!(out, "{}", recipients(readers)))?;
        let (recorded, holders) = match &self.state {
            State::Absent { holders } => (None, holders),
            State::Recorded(recorded) => (Some(recorded.as_ref()), &recorded.holders),
        };
        holders.iter().try_for_each(|held| writeln!(out, "Held by {} on {} since {} for `{}`", held.user, held.host, held.started, held.command))?;
        let Some(recorded) = recorded else { return writeln!(out, "No recorded state") };
        writeln!(out, "State basis {}", recorded.basis)?;
        for (label, identity) in [("Pending", &recorded.pending), ("Applied", &recorded.applied)] {
            identity.iter().try_for_each(|value| writeln!(out, "{label} release {} ({})", value.revision, value.fingerprint))?;
        }
        recorded.revisions.iter().try_for_each(|committed| writeln!(out, "Committed revision {committed}"))?;
        for (address, record) in &recorded.resources {
            record.standing.iter().filter(|_| address.kind() == Kind::Release).try_for_each(|request| writeln!(out, "{address} is {} since {}", request.id, request.at))?;
            object(record).iter().try_for_each(|id| writeln!(out, "{address} is {id}"))?;
            record.open().iter().try_for_each(|request| {
                let state = if request.receipt.is_some() { "sent" } else { "not sent" };
                writeln!(out, "{address} has request {} to {} it since {}, {state}", request.id, request.action, request.at)
            })?;
        }
        recorded.hosts.keys().try_for_each(|name| writeln!(out, "Machine {name} has a recorded SSH identity"))?;
        recorded.volumes.iter().try_for_each(|(instance, machine)| writeln!(out, "Instance {instance} on {machine}"))?;
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct History {
    pub environment: Name,
    pub revisions: Vec<Committed>,
}

impl fmt::Display for History {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Revision history for {}", self.environment)?;
        self.revisions.iter().try_for_each(|committed| writeln!(out, "  {committed}"))
    }
}

#[derive(Debug, Serialize)]
pub struct ClaimRemoval {
    pub environment: Name,
    pub removed: Vec<Holder>,
}

impl fmt::Display for ClaimRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, removed } = self;
        if removed.is_empty() {
            return writeln!(out, "claim on {environment}: absent");
        }
        removed.iter().try_for_each(|Holder { user, host, program, command, started }| {
            writeln!(out, "claim on {environment}: removed\n  user: {user}\n  host: {host}\n  program: {program}\n  command: {command}\n  started: {started}")
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Transfer {
    pub backend: Name,
    pub from: String,
    pub to: String,
    pub state: Option<Store>,
    pub environments: BTreeSet<Name>,
}

impl fmt::Display for Transfer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, from, to, state, environments } = self;
        if environments.is_empty() {
            return writeln!(out, "No state of {backend} moved from {from} to {to}");
        }
        writeln!(out, "State of {backend} moved from {from} to {to}")?;
        environments.iter().try_for_each(|environment| writeln!(out, "  {environment}"))?;
        match state {
            Some(store) => writeln!(out, "Set `state` in the definition to {}", serde_json::to_string(store).map_err(|_| fmt::Error)?),
            None => writeln!(out, "Remove `state` from the definition"),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Shared {
    pub backend: Name,
    pub readers: Readers,
    pub environments: BTreeSet<Name>,
}

impl fmt::Display for Shared {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.environments.is_empty() {
            return writeln!(out, "No state of {} was sealed again", self.backend);
        }
        writeln!(out, "State of {} sealed again", self.backend)?;
        self.environments.iter().try_for_each(|environment| writeln!(out, "  {environment}"))?;
        write!(out, "{}", recipients(&self.readers))
    }
}

fn recipients(readers: &Readers) -> impl fmt::Display { fmt::from_fn(|out| readers.iter().try_for_each(|reader| writeln!(out, "Reader {}…", reader.get(..24).unwrap_or(reader)))) }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn inspect(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Inspection, DeploymentError> {
    run.bounded(async || {
        let storage = stored(document, host, environment).await?;
        let readers = OptionFuture::from(document.state.as_ref().map(|_| storage.readers(environment))).await.transpose()?.flatten();
        let state = match storage.inspect(environment).await? {
            (Some(state), holders) => State::Recorded(Box::new(StateRecord::from_state(state, holders)?)),
            (None, holders) => State::Absent { holders },
        };
        Ok(Inspection { backend: document.backend.clone(), environment: environment.clone(), readers, state })
    })
    .await
}

pub async fn history(run: &Run, document: &Document, host: &Host, environment: &Name, limit: Option<NonZero<usize>>) -> Result<History, DeploymentError> {
    run.bounded(async || {
        let retained = stored(document, host, environment).await?.read(environment).await?;
        let revisions = retained.history().take(limit.map_or(usize::MAX, NonZero::get)).collect();
        Ok(History { environment: environment.clone(), revisions })
    })
    .await
}

async fn stored(document: &Document, host: &Host, environment: &Name) -> Result<ClaimStore, DeploymentError> {
    ClaimStore::declared(document, host, &state_inputs(document, host, environment).await?).await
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

pub async fn unlock(run: &Run, document: &Document, host: &Host, environment: Name, addresses: &[Address]) -> Result<ClaimRemoval, DeploymentError> {
    run.bounded(async || {
        let storage = ClaimStore::unread(document, host, &state_inputs(document, host, &environment).await?).await?;
        let removed = storage.unlock(&environment, &if addresses.is_empty() { Scope::everything() } else { Scope::write(addresses) }).await?;
        Ok(ClaimRemoval { environment, removed })
    })
    .await
}

pub async fn transfer(run: &Run, document: &Document, host: &Host, to: Option<Store>) -> Result<(Transfer, Option<DeploymentError>), DeploymentError> {
    if document.state == to {
        let reason = "the definition already keeps its state there. Move with the definition that names the previous store".to_owned();
        return Err(DeploymentError::Destination { name: placed(to.as_ref()), reason });
    }
    let target = Document { state: to, ..document.clone() }.compile()?.into_document();
    run.bounded(async || ClaimStore::declared(&target, host, &state_inputs(document, host, leading(document)).await?).await).await?;
    let (environments, failure) = each(run, document, host, async |origin, environment, held| {
        let destination = ClaimStore::declared(&target, host, held).await?;
        Ok(origin.transfer(environment, &destination, &host.claimant("state move")).await?)
    })
    .await?;
    Ok((Transfer { backend: document.backend.clone(), from: placed(document.state.as_ref()), to: placed(target.state.as_ref()), state: target.state, environments }, failure))
}

pub async fn share(run: &Run, document: &Document, host: &Host, readers: Readers) -> Result<(Shared, Option<DeploymentError>), DeploymentError> {
    let local = || DeploymentError::Destination { name: placed(None), reason: "its files are open to this user alone. Move the state to a shared store first".to_owned() };
    document.state.as_ref().ok_or_else(local)?;
    let (environments, failure) = each(run, document, host, async |store, environment, _| Ok(store.share(environment, &readers, &host.claimant("state share")).await?)).await?;
    Ok((Shared { backend: document.backend.clone(), readers, environments }, failure))
}

async fn each(
    run: &Run,
    document: &Document,
    host: &Host,
    change: impl AsyncFn(&ClaimStore, &Name, &Secrets) -> Result<(), DeploymentError>,
) -> Result<(BTreeSet<Name>, Option<DeploymentError>), DeploymentError> {
    let shared = run.bounded(async || state_inputs(document, host, leading(document)).await).await?;
    let listing = run.bounded(async || ClaimStore::declared(document, host, &shared).await).await?;
    let mut changed = BTreeSet::new();
    loop {
        let next = run.bounded(async || Ok(listing.stored().await?.difference(&changed).next().cloned())).await;
        let environment = match next {
            Ok(None) => return Ok((changed, None)),
            Ok(Some(environment)) => environment,
            Err(ended) => return Ok((changed, Some(ended))),
        };
        let attempted = async {
            let own = OptionFuture::from(document.environment(&environment).map(|_| state_inputs(document, host, &environment))).await.transpose()?;
            let held = own.as_ref().unwrap_or(&shared);
            change(&ClaimStore::declared(document, host, held).await?, &environment, held).await
        };
        match attempted.await {
            Ok(()) => changed.insert(environment),
            Err(error) => return Ok((changed, Some(error.at(Segment::Environment(environment))))),
        };
    }
}

pub(crate) async fn readers(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Option<Readers>, DeploymentError> {
    run.bounded(async || Ok(stored(document, host, environment).await?.readers(environment).await?)).await
}

pub(crate) async fn unsealed(run: &Run, document: &Document, host: &Host, environment: &Name, sealed: &[u8]) -> Result<SecretSlice<u8>, DeploymentError> {
    run.bounded(async || Ok(state_key(&state_inputs(document, host, environment).await?, "this saved plan")?.open(sealed)?)).await
}

fn leading(document: &Document) -> &Name { document.environments.first().map_or(&document.backend, |environment| environment.id.name()) }

fn placed(store: Option<&Store>) -> String { store.map_or_else(|| "the files of this computer".to_owned(), ToString::to_string) }
