use core::fmt;
use core::num::NonZero;

use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, LOCAL, Segment};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Holder, Readers, Scope};

use crate::DeploymentError;
use crate::definition::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::releases::delivery::preview;
use crate::rotation::Rotated;
use crate::state::{ClaimStore, Committed, DeploymentIdentity, Observation, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod adoption;
mod partitions;
mod repair;
mod settlement;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATE]

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Inspection {
    pub backend: Name,
    pub environment: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub readers: Option<Readers>,
    pub holders: Vec<Holder>,
    pub state: Option<Box<StateRecord>>,
}

impl fmt::Display for Inspection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, environment, readers, holders, state } = self;
        writeln!(out, "State of {backend}.{environment}")?;
        readers.iter().try_for_each(|readers| write!(out, "{}", recipients(readers)))?;
        holders.iter().try_for_each(|holder| writeln!(out, "Claimed {holder}"))?;
        match state {
            Some(state) => write!(out, "{state}"),
            None => writeln!(out, "No recorded state"),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct StateRecord {
    pub basis: Fingerprint,
    pub revisions: Vec<Committed>,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Rotated>,
    pub contents: Withheld<Snapshot>,
}

impl StateRecord {
    fn new(state: Snapshot, environment: &Name) -> Result<Self, DeploymentError> {
        Ok(Self {
            basis: state.fingerprint()?,
            revisions: state.history().collect(),
            pending: state.pending().cloned(),
            applied: state.applied().cloned(),
            rotation: state.rotation.as_ref().map(|rotation| rotation.receipt(environment)),
            contents: state.into(),
        })
    }
}

impl fmt::Display for StateRecord {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { basis, revisions, pending, applied, rotation, contents } = self;
        writeln!(out, "State basis {basis}")?;
        contents.rollback_hold.iter().try_for_each(|rollback| writeln!(out, "Delivery held at rollback {rollback}"))?;
        pending.iter().try_for_each(|release| writeln!(out, "Pending release {} ({})", release.revision, release.fingerprint))?;
        applied.iter().try_for_each(|release| writeln!(out, "Applied release {} ({})", release.revision, release.fingerprint))?;
        revisions.iter().try_for_each(|revision| writeln!(out, "Committed revision {revision}"))?;
        rotation.iter().try_for_each(|rotation| write!(out, "{rotation}"))?;
        contents.records.iter().try_for_each(|(address, record)| {
            record.current.iter().filter(|_| address.kind() == Kind::Release).try_for_each(|release| writeln!(out, "{address} is {} since {}", release.id, release.at))?;
            contents.removable(address).ok().flatten().iter().try_for_each(|object| writeln!(out, "{address} is {}", object.identity.id))?;
            let mut leftovers = record.abandoned.iter().filter_map(|order| Some((address.child(Segment::Order(order.id)), order.object().ok()??)));
            leftovers.try_for_each(|(order, object)| writeln!(out, "{order} failed and left {}", object.identity.id))?;
            record.open().iter().try_for_each(|request| writeln!(out, "{address} has open request {} to {} it since {}", request.id, request.action, request.at))
        })?;
        contents.hosts.keys().try_for_each(|machine| writeln!(out, "Machine {machine} has a recorded SSH identity"))?;
        contents.stored().try_for_each(|(instance, machine)| writeln!(out, "Instance {instance} on {machine}"))
    }
}

// --- [REVISIONS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct History {
    pub environment: Name,
    pub revisions: Vec<Committed>,
}

impl fmt::Display for History {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Revision history for {}", self.environment)?;
        self.revisions.iter().try_for_each(|revision| writeln!(out, "  {revision}"))
    }
}

// --- [CLAIMS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ClaimRemoval {
    pub environment: Name,
    pub addresses: Vec<Address>,
    pub removed: Vec<Holder>,
}

impl fmt::Display for ClaimRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, addresses, removed } = self;
        match (removed.as_slice(), addresses.as_slice()) {
            ([], []) => writeln!(out, "Unlock ended no claims in {environment}"),
            ([], addresses) => writeln!(out, "Unlock ended no claims overlapping {} in {environment}", addresses.iter().format(", ")),
            (holders, _) => holders.iter().try_for_each(|holder| writeln!(out, "Ended the claim on {environment} {holder}")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recipients(readers: &Readers) -> impl fmt::Display { fmt::from_fn(|out| readers.iter().try_for_each(|reader| writeln!(out, "Reader {}…", reader.get(..24).unwrap_or(reader)))) }

pub async fn inspect(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Inspection, DeploymentError> {
    run.bounded(async || {
        let store = storage(document, host, environment, ClaimStore::declared).await?;
        let Observation { snapshot, holders, .. } = store.inspect(environment).await?;
        Ok(Inspection {
            backend: document.backend.clone(),
            environment: environment.clone(),
            readers: store.environment(environment).readers().await?,
            holders,
            state: snapshot.map(|state| StateRecord::new(state, environment)).transpose()?.map(Box::new),
        })
    })
    .await
}

pub async fn history(run: &Run, document: &Document, host: &Host, environment: &Name, limit: Option<NonZero<usize>>) -> Result<History, DeploymentError> {
    let state = run.bounded(async || Ok::<_, DeploymentError>(storage(document, host, environment, ClaimStore::declared).await?.read(environment).await?)).await?;
    Ok(History { environment: environment.clone(), revisions: state.history().take(limit.map_or(usize::MAX, NonZero::get)).collect() })
}

pub async fn unlock(run: &Run, document: &Document, host: &Host, environment: Name, addresses: &[Address]) -> Result<ClaimRemoval, DeploymentError> {
    let scope = match addresses {
        [] => Scope::everything(),
        [_, ..] => Scope::write(addresses),
    };
    run.bounded(async || {
        let store = storage(document, host, &environment, ClaimStore::unread).await?;
        let removed = store.environment(&environment).take_over(&scope).await?;
        Ok(ClaimRemoval { environment, addresses: addresses.to_vec(), removed })
    })
    .await
}

async fn storage(
    document: &Document,
    host: &Host,
    name: &Name,
    open: impl AsyncFnOnce(&Document, &Host, Option<&Environment>) -> Result<ClaimStore, DeploymentError>,
) -> Result<ClaimStore, DeploymentError> {
    match (name.as_ref(), document.environment(name)) {
        (LOCAL, _) => Ok(ClaimStore::local(document, host)),
        (_, Some(declared)) => open(document, host, Some(declared)).await,
        (_, None) => {
            let store = open(document, host, preview::index_environment(document)).await?;
            let previews = store.previews();
            let is_preview = previews.environment(name).is_initialized().await?;
            Ok(if is_preview { previews } else { store })
        }
    }
}

fn declared_machine<'definition>(environment: &'definition Environment, name: &Name) -> Result<&'definition Machine, DeploymentError> {
    let declared = environment.machines.iter().find(|machine| machine.id.name() == name && machine.reach() != Reach::Priced);
    declared.ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no declared server or direct SSH host with this name", environment.id) })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use adoption::{Adoption, adopt};
pub use partitions::{Partition, Rewrite, Rewritten, share, transfer};
pub use repair::{RepairReport, repair};
pub use settlement::{Decision, decide};
