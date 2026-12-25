use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use secrecy::SecretSlice;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, LOCAL, Segment};
use zirbana_placement::services::hosted_service;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Holder, Readers, Scope, StateFailure};

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::ownership::checkout;
use crate::state::{ClaimStore, Committed, DeploymentIdentity, Snapshot, state_key};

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
        self.holders.iter().try_for_each(|held| writeln!(out, "Claimed {held}"))?;
        let Some(StateRecord { basis, revisions, pending, applied, contents }) = self.state.as_deref() else { return writeln!(out, "No recorded state") };
        writeln!(out, "State basis {basis}")?;
        [("Pending", pending), ("Applied", applied)]
            .into_iter()
            .try_for_each(|(label, identity)| identity.iter().try_for_each(|identity| writeln!(out, "{label} release {} ({})", identity.revision, identity.fingerprint)))?;
        revisions.iter().try_for_each(|committed| writeln!(out, "Committed revision {committed}"))?;
        for (address, record) in &contents.records {
            record.standing.iter().filter(|_| address.kind() == Kind::Release).try_for_each(|request| writeln!(out, "{address} is {} since {}", request.id, request.at))?;
            contents.held(address).ok().flatten().iter().try_for_each(|held| writeln!(out, "{address} is {}", held.identity.id))?;
            record.left().try_for_each(|request| {
                let left = request.owned().map_or_else(|fault| fault.to_string(), |owned| owned.iter().map(|held| &held.identity.id).join(", "));
                writeln!(out, "{address} still has what the failed request {} left: {left}", request.id)
            })?;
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
    pub addresses: Vec<Address>,
    pub removed: Vec<Holder>,
}

impl fmt::Display for ClaimRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, addresses, removed } = self;
        match (removed.as_slice(), addresses.as_slice()) {
            ([], []) => writeln!(out, "Nobody holds a claim on {environment}"),
            ([], addresses) => writeln!(out, "Nobody holds {} in {environment}", addresses.iter().format(", ")),
            (removed, _) => removed.iter().try_for_each(|holder| writeln!(out, "Ended the claim on {environment} {holder}")),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Rewritten {
    pub backend: Name,
    #[serde(flatten)]
    pub rewrite: Rewrite,
    pub environments: BTreeSet<Name>,
    pub remaining: BTreeSet<Name>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Rewrite {
    Moved { from: Withheld<Option<Box<Store>>>, to: Withheld<Option<Box<Store>>> },
    Shared { readers: Readers },
}

impl fmt::Display for Rewritten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, rewrite, environments, remaining } = self;
        match rewrite {
            Rewrite::Moved { from, to } => writeln!(out, "Moving the state of {backend} from {} to {}", placed((**from).as_deref()), placed((**to).as_deref()))?,
            Rewrite::Shared { readers } => write!(out, "Sealing the state of {backend}\n{}", recipients(readers))?,
        }
        environments.iter().try_for_each(|environment| writeln!(out, "  {environment} done"))?;
        remaining.iter().try_for_each(|environment| writeln!(out, "  {environment} is not finished"))?;
        match rewrite {
            _ if !remaining.is_empty() => writeln!(out, "Keep the definition and run the same command again to finish"),
            Rewrite::Moved { to, .. } if to.is_none() => writeln!(out, "Remove `state` from the definition"),
            Rewrite::Moved { to, .. } => writeln!(out, "Set `state` in the definition to {}", serde_json::to_string(to).map_err(|_| fmt::Error)?),
            Rewrite::Shared { .. } if environments.is_empty() => writeln!(out, "No environment has state yet. Share again after the first `apply`"),
            Rewrite::Shared { .. } => Ok(()),
        }
    }
}

fn recipients(readers: &Readers) -> impl fmt::Display { fmt::from_fn(|out| readers.iter().try_for_each(|reader| writeln!(out, "Reader {}…", reader.get(..24).unwrap_or(reader)))) }

fn placed(store: Option<&Store>) -> String { store.map_or_else(|| "the files of this computer".to_owned(), ToString::to_string) }

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ONE_ENVIRONMENT]

pub async fn inspect(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Inspection, DeploymentError> {
    run.bounded(async || {
        let storage = stored(document, host, environment).await?;
        let named = storage.environment(environment);
        let (inspected, readers) = tokio::join!(storage.inspect(environment), named.readers());
        let ((state, holders), readers) = (inspected?, readers?);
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
            _ => ClaimStore::unread(document, host, &held(document, host, &environment).await?).await?,
        };
        let removed = storage.environment(&environment).take_over(&scope).await?;
        Ok(ClaimRemoval { environment, addresses: addresses.to_vec(), removed })
    })
    .await
}

pub(crate) async fn readers(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Option<Readers>, DeploymentError> {
    run.bounded(async || Ok(stored(document, host, environment).await?.environment(environment).readers().await?)).await
}

pub(crate) async fn unsealed(run: &Run, document: &Document, host: &Host, environment: &Name, sealed: &[u8]) -> Result<SecretSlice<u8>, DeploymentError> {
    run.bounded(async || Ok(state_key(&held(document, host, environment).await?, "this saved plan")?.open(sealed)?)).await
}

// --- [EVERY_ENVIRONMENT]

pub async fn transfer(run: &Run, document: &Document, host: &Host, to: Option<Store>) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let settled = || {
        let reason = "the definition already keeps its state there. Move with the definition that names the previous store".to_owned();
        DeploymentError::Destination { name: placed(to.as_ref()), reason }
    };
    (document.state != to).ok_or_else(settled)?;
    let (target, holder) = (Document { state: to, ..document.clone() }.compile()?.into_document(), host.claimant("state move"));
    let rewrite = Rewrite::Moved { from: document.state.clone().map(Box::new).into(), to: target.state.clone().map(Box::new).into() };
    let open = async |held: &Secrets| ClaimStore::declared(&target, host, held).await;
    let moving = each(run, document, host, rewrite, open, async |origin, destination, environment| {
        origin.environment(environment).transfer::<Address, Snapshot>(&destination.environment(environment), &holder).await
    });
    moving.await
}

pub async fn share(run: &Run, document: &Document, host: &Host, readers: Readers) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let local = || DeploymentError::Destination { name: placed(None), reason: "its files are open to this user alone. Move the state to a shared store first".to_owned() };
    document.state.as_ref().ok_or_else(local)?;
    let (rewrite, holder) = (Rewrite::Shared { readers: readers.clone() }, host.claimant("state share"));
    let sealing = each(run, document, host, rewrite, async |_: &Secrets| Ok(()), async |store, &(), environment| store.environment(environment).share::<Address, Snapshot>(&readers, &holder).await);
    sealing.await
}

async fn each<Beside>(
    run: &Run,
    document: &Document,
    host: &Host,
    rewrite: Rewrite,
    beside: impl AsyncFn(&Secrets) -> Result<Beside, DeploymentError>,
    change: impl AsyncFn(&ClaimStore, &Beside, &Name) -> Result<(), StateFailure>,
) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let opening = run.bounded(async || {
        let open = async |config: Option<&Name>| {
            let secrets = credentials(document, host, config).await?;
            Ok::<_, DeploymentError>((ClaimStore::declared(document, host, &secrets).await?, beside(&secrets).await?))
        };
        let leading = secret_configuration(document, None);
        let (store, other) = open(leading).await?;
        let listed = store.environments().await?.into_iter().map(|environment| (secret_configuration(document, document.environment(&environment)), [environment]));
        let mut configured = grouped::<_, _, BTreeSet<_>>(listed);
        let first = ((store, other), configured.remove(&leading).unwrap_or_default());
        let others = join_all(configured.into_iter().map(async |(config, environments)| Ok::<_, DeploymentError>((open(config).await?, environments)))).await;
        others.into_iter().chain([Ok(first)]).collect::<Result<Vec<_>, _>>()
    });
    let opened = opening.await?;
    let listed = opened.iter().flat_map(|(stores, environments)| environments.iter().map(move |environment| (stores, environment))).collect::<Vec<_>>();
    let changing = stream::iter(listed.iter().copied()).take_until(run.interrupted()).map(async |((store, other), environment)| (environment, change(store, other, environment).await));
    let changed = changing.buffer_unordered(run.parallel.get()).collect::<BTreeMap<_, _>>().await;
    let unstarted = (changed.len() < listed.len()).then(async || run.ended(run.interrupted().await));
    let ended = OptionFuture::from(unstarted).await;
    let (environments, failed): (BTreeSet<_>, Vec<_>) = changed.into_iter().partition_map(|(environment, result)| match result {
        Ok(()) => Either::Left(environment.clone()),
        Err(error) => Either::Right((environment.clone(), DeploymentError::from(error))),
    });
    let remaining = listed.into_iter().map(|(_, environment)| environment).filter(|environment| !environments.contains(*environment)).cloned().collect();
    let failure = DeploymentError::all(failed.into_iter().map(|(name, error)| error.at(Segment::Environment(name))).chain(ended)).err();
    Ok((Rewritten { backend: document.backend.clone(), rewrite, environments, remaining }, failure))
}

// --- [ACCESS]

async fn stored(document: &Document, host: &Host, environment: &Name) -> Result<ClaimStore, DeploymentError> {
    match environment.as_ref() {
        LOCAL => Ok(ClaimStore::checkout(&host.home, &checkout(&document.backend, &host.root).name).renaming(document)),
        _ => ClaimStore::declared(document, host, &held(document, host, environment).await?).await,
    }
}

async fn held(document: &Document, host: &Host, environment: &Name) -> Result<Secrets, DeploymentError> {
    let config = document.state.as_ref().and_then(|_| secret_configuration(document, document.environment(environment)));
    credentials(document, host, config).await
}

async fn credentials(document: &Document, host: &Host, config: Option<&Name>) -> Result<Secrets, DeploymentError> {
    let managed = config.map(|config| Secrets::managed(host, &document.backend, config));
    Ok(OptionFuture::from(managed).await.transpose()?.unwrap_or_default())
}

fn secret_configuration<'document>(document: &'document Document, named: Option<&'document Environment>) -> Option<&'document Name> {
    let named = named.or_else(|| document.environments.first())?;
    let is_managed = matches!(hosted_service(document, named, ServiceKind::SecretStore), Some(HostedService::DopplerProject {}));
    is_managed.then(|| named.secret_configuration())
}
