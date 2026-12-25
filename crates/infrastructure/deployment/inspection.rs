use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use secrecy::SecretSlice;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, LOCAL, Segment};
use zirbana_placement::services::hosted_service;
use zirbana_provisioning::record::Record;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Holder, Readers, Scope};

use crate::DeploymentError;
use crate::accounts::credentials::{DOPPLER_TOKEN, ROOT_KEY, Secret};
use crate::accounts::{AccountError, Secrets};
use crate::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::ownership::checkout;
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
    pub holders: Vec<Holder>,
    pub state: Option<Box<StateRecord>>,
}

#[derive(Debug, Serialize)]
pub struct StateRecord {
    pub basis: Fingerprint,
    pub revisions: Vec<Committed>,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    pub contents: Withheld<Snapshot>,
}

impl fmt::Display for Inspection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "State of {}.{}", self.backend, self.environment)?;
        self.readers.iter().try_for_each(|readers| write!(out, "{}", recipients(readers)))?;
        self.holders.iter().try_for_each(|held| writeln!(out, "Held by {} on {} since {} for `{}`", held.user, held.host, held.started, held.command))?;
        let Some(StateRecord { basis, revisions, pending, applied, contents }) = self.state.as_deref() else { return writeln!(out, "No recorded state") };
        writeln!(out, "State basis {basis}")?;
        [("Pending", pending), ("Applied", applied)]
            .into_iter()
            .try_for_each(|(label, identity)| identity.iter().try_for_each(|identity| writeln!(out, "{label} release {} ({})", identity.revision, identity.fingerprint)))?;
        revisions.iter().try_for_each(|committed| writeln!(out, "Committed revision {committed}"))?;
        for (address, record) in &contents.records {
            record.standing.iter().filter(|_| address.kind() == Kind::Release).try_for_each(|request| writeln!(out, "{address} is {} since {}", request.id, request.at))?;
            object(record).iter().try_for_each(|id| writeln!(out, "{address} is {id}"))?;
            record.open().iter().try_for_each(|request| {
                let state = if request.receipt.is_some() { "sent" } else { "not sent" };
                writeln!(out, "{address} has request {} to {} it since {}, {state}", request.id, request.action, request.at)
            })?;
        }
        contents.hosts.keys().try_for_each(|name| writeln!(out, "Machine {name} has a recorded SSH identity"))?;
        contents.volumes.iter().try_for_each(|(instance, machine)| writeln!(out, "Instance {instance} on {machine}"))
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
    pub state: Withheld<Option<Store>>,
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
        match &**state {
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

fn object(record: &Record<Address>) -> Option<&str> { record.outputs()?.values.get(OBJECT)?.pointer("/identity/id")?.as_str() }

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ONE_ENVIRONMENT]

pub async fn inspect(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Inspection, DeploymentError> {
    run.bounded(async || {
        let storage = stored(document, host, environment).await?;
        let readers = OptionFuture::from(document.state.as_ref().map(async |_| storage.environment(environment).readers().await)).await.transpose()?.flatten();
        let (state, holders) = storage.inspect(environment).await?;
        let recorded = state.map(|state| {
            let (basis, revisions, pending, applied) = (state.basis()?, state.history().collect(), state.pending().cloned(), state.applied().cloned());
            Ok::<_, DeploymentError>(Box::new(StateRecord { basis, revisions, pending, applied, contents: state.into() }))
        });
        Ok(Inspection { backend: document.backend.clone(), environment: environment.clone(), readers, holders, state: recorded.transpose()? })
    })
    .await
}

pub async fn history(run: &Run, document: &Document, host: &Host, environment: &Name, limit: Option<NonZero<usize>>) -> Result<History, DeploymentError> {
    let state = run.bounded(async || Ok::<_, DeploymentError>(stored(document, host, environment).await?.read(environment).await?)).await?;
    Ok(History { environment: environment.clone(), revisions: state.history().take(limit.map_or(usize::MAX, NonZero::get)).collect() })
}

pub async fn unlock(run: &Run, document: &Document, host: &Host, environment: Name, addresses: &[Address]) -> Result<ClaimRemoval, DeploymentError> {
    let scope = if addresses.is_empty() { Scope::everything() } else { Scope::write(addresses) };
    run.bounded(async || {
        let storage = match environment.as_ref() {
            LOCAL => stored(document, host, &environment).await?,
            _ => ClaimStore::unread(document, host, &state_inputs(document, host, &environment).await?).await?,
        };
        let removed = storage.environment(&environment).take_over(&scope).await?;
        Ok(ClaimRemoval { environment, removed })
    })
    .await
}

pub(crate) async fn readers(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Option<Readers>, DeploymentError> {
    run.bounded(async || Ok(stored(document, host, environment).await?.environment(environment).readers().await?)).await
}

pub(crate) async fn unsealed(run: &Run, document: &Document, host: &Host, environment: &Name, sealed: &[u8]) -> Result<SecretSlice<u8>, DeploymentError> {
    run.bounded(async || Ok(state_key(&state_inputs(document, host, environment).await?, "this saved plan")?.open(sealed)?)).await
}

// --- [EVERY_ENVIRONMENT]

pub async fn transfer(run: &Run, document: &Document, host: &Host, to: Option<Store>) -> Result<(Transfer, Option<DeploymentError>), DeploymentError> {
    if document.state == to {
        let reason = "the definition already keeps its state there. Move with the definition that names the previous store".to_owned();
        return Err(DeploymentError::Destination { name: placed(to.as_ref()), reason });
    }
    let target = Document { state: to, ..document.clone() }.compile()?.into_document();
    run.bounded(async || ClaimStore::declared(&target, host, &state_inputs(document, host, leading(document)).await?).await).await?;
    let moving = each(run, document, host, async |origin, environment, held| {
        let destination = ClaimStore::declared(&target, host, held).await?;
        Ok(origin.environment(environment).transfer::<Address, Snapshot>(&destination.environment(environment), &host.claimant("state move")).await?)
    });
    let (environments, failure) = moving.await?;
    Ok((Transfer { backend: document.backend.clone(), from: placed(document.state.as_ref()), to: placed(target.state.as_ref()), state: target.state.into(), environments }, failure))
}

pub async fn share(run: &Run, document: &Document, host: &Host, readers: Readers) -> Result<(Shared, Option<DeploymentError>), DeploymentError> {
    let local = || DeploymentError::Destination { name: placed(None), reason: "its files are open to this user alone. Move the state to a shared store first".to_owned() };
    document.state.as_ref().ok_or_else(local)?;
    let sealing = each(run, document, host, async |store, environment, _| Ok(store.environment(environment).share::<Address, Snapshot>(&readers, &host.claimant("state share")).await?));
    let (environments, failure) = sealing.await?;
    Ok((Shared { backend: document.backend.clone(), readers, environments }, failure))
}

async fn each(
    run: &Run,
    document: &Document,
    host: &Host,
    change: impl AsyncFn(&ClaimStore, &Name, &Secrets) -> Result<(), DeploymentError>,
) -> Result<(BTreeSet<Name>, Option<DeploymentError>), DeploymentError> {
    let shared = run.bounded(async || state_inputs(document, host, leading(document)).await).await?;
    let listed = run.bounded(async || Ok::<_, DeploymentError>(ClaimStore::declared(document, host, &shared).await?.environments().await?)).await?;
    let mut changed = BTreeSet::new();
    for environment in listed {
        let attempted = async {
            run.bounded(async || Ok::<_, DeploymentError>(())).await?;
            let own = OptionFuture::from(document.environment(&environment).map(|_| state_inputs(document, host, &environment))).await.transpose()?;
            let held = own.as_ref().unwrap_or(&shared);
            change(&ClaimStore::declared(document, host, held).await?, &environment, held).await
        };
        match attempted.await {
            Ok(()) => changed.insert(environment),
            Err(error) => return Ok((changed, Some(error.at(Segment::Environment(environment))))),
        };
    }
    Ok((changed, None))
}

// --- [ACCESS]

async fn stored(document: &Document, host: &Host, environment: &Name) -> Result<ClaimStore, DeploymentError> {
    match environment.as_ref() {
        LOCAL => Ok(ClaimStore::checkout(&host.home, &checkout(&document.backend, &host.root).name).renaming(document)),
        _ => ClaimStore::declared(document, host, &state_inputs(document, host, environment).await?).await,
    }
}

async fn state_inputs(document: &Document, host: &Host, environment: &Name) -> Result<Secrets, DeploymentError> {
    if document.state.is_none() {
        return Ok(Secrets::default());
    }
    let named = document.environment(environment);
    let is_managed = match named {
        Some(named) => matches!(hosted_service(document, named, ServiceKind::SecretStore), Some(HostedService::DopplerProject {})),
        None => document.hosted.iter().any(|candidate| matches!(candidate, HostedService::DopplerProject {})),
    };
    let config = named.map_or(environment, Environment::secret_configuration);
    let root = std::env::var(ROOT_KEY).ok().filter(|value| !value.trim().is_empty());
    match (is_managed, host.doppler_token.as_ref(), root) {
        (true, None, _) => {
            let credential = Secret::Named(literal!(VariableName, DOPPLER_TOKEN));
            Err(AccountError::MissingCredential { target: format!("Doppler project {}, config {config}", document.backend), credential }.into())
        }
        (true, Some(token), _) => Ok(Secrets::read(token, &document.backend, config).await?),
        (false, Some(token), None) if named.is_none() => Ok(Secrets::read(token, &document.backend, config).await?),
        (false, _, root) => Ok(Secrets { names: root.map(|root| (ROOT_KEY.to_owned(), root.into())).into_iter().collect::<BTreeMap<_, _>>(), ..Secrets::default() }),
    }
}

fn leading(document: &Document) -> &Name { document.environments.first().map_or(&document.backend, |environment| environment.id.name()) }

fn placed(store: Option<&Store>) -> String { store.map_or_else(|| "the files of this computer".to_owned(), ToString::to_string) }
