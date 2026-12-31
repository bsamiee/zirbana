use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_provisioning::record::Record;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Holder, Readers, Scope};

use crate::DeploymentError;
use crate::definition::disclosure::Withheld;
use crate::errors::refused;
use crate::host::Host;
use crate::operator::Context;
use crate::releases::delivery::preview;
use crate::rotation::Rotated;
use crate::state::work::Disclosed;
use crate::state::work::clusters::{Cluster, ClusterDetails};
use crate::state::{ClaimStore, Committed, DeploymentIdentity, Observation, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod adoption;
mod partitions;
mod settlement;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATE]

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct StateRecord {
    pub basis: Fingerprint,
    pub revisions: Vec<Committed>,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Rotated>,
    pub objects: BTreeMap<Address, String>,
    pub records: BTreeMap<Address, Record<Disclosed>>,
    pub contents: Withheld<Snapshot>,
}

impl StateRecord {
    fn new(state: Snapshot, environment: &Name) -> Result<Self, DeploymentError> {
        Ok(Self {
            basis: state.fingerprint()?,
            revisions: state.releases.history().collect(),
            pending: state.releases.pending().cloned(),
            applied: state.releases.applied().cloned(),
            rotation: Rotated::recorded(&state, environment),
            objects: state.records.keys().filter_map(|address| Some((address.clone(), state.object(address)?.identity.id.clone()))).collect(),
            records: state.all_records().map(|(address, record)| (address, Disclosed::record(record.clone()))).collect(),
            contents: state.into(),
        })
    }
}

impl fmt::Display for StateRecord {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { basis, revisions, pending, applied, rotation, objects, records, contents } = self;
        writeln!(out, "State basis {basis}")?;
        contents.rollback_hold.iter().try_for_each(|rollback| writeln!(out, "Delivery held at rollback {rollback}"))?;
        pending.iter().try_for_each(|release| writeln!(out, "Pending release {} ({})", release.revision, release.fingerprint))?;
        applied.iter().try_for_each(|release| writeln!(out, "Applied release {} ({})", release.revision, release.fingerprint))?;
        revisions.iter().try_for_each(|revision| writeln!(out, "Committed revision {revision}"))?;
        rotation.iter().try_for_each(|rotation| write!(out, "{rotation}"))?;
        records.iter().try_for_each(|(address, record)| {
            record
                .current
                .iter()
                .filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]))
                .try_for_each(|release| writeln!(out, "{address} is {} since {}", release.id, release.at))?;
            objects.get(address).iter().try_for_each(|id| writeln!(out, "{address} is {id}"))?;
            let mut leftovers = record.abandoned.iter().filter_map(|order| Some((address.child(Segment::Order(order.id)), order.object()?)));
            leftovers.try_for_each(|(order, object)| writeln!(out, "{order} failed and left {}", object.identity.id))?;
            record.open().iter().try_for_each(|request| writeln!(out, "{address} has open request {} to {} it since {}", request.id, request.action, request.at))
        })?;
        let mut clusters = records.keys().filter_map(|address| Some((address, contents.outputs::<Cluster>(address)?)));
        clusters.try_for_each(|(address, ClusterDetails { server, namespace, .. })| writeln!(out, "{address} is namespace {namespace} at {server}"))?;
        contents.hosts.keys().try_for_each(|machine| writeln!(out, "Machine {} has a recorded SSH identity", machine.name()))?;
        contents.stored().try_for_each(|(instance, machine)| writeln!(out, "Instance {instance} on {machine}"))
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema, derive_more::Display)]
#[display("Revision history for {environment}\n{}", revisions.iter().format_with("", |revision, out| out(&format_args!("  {revision}\n"))))]
pub struct History {
    pub environment: Name,
    pub revisions: Vec<Committed>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema, derive_more::Display)]
#[schemars(rename = "AuthorityReport")]
pub struct Certificates {
    #[schemars(description = "Certificates of the environment's own authority in PEM. While another one takes over, both are here")]
    pub certificates: String,
}

// --- [CLAIMS]

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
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

impl Context<'_> {
    pub async fn inspect(&self, environment: &Name) -> Result<Inspection, DeploymentError> {
        let Observation { snapshot, holders, readers } = self.observed(environment).await?;
        let state = snapshot.map(|state| StateRecord::new(state, environment)).transpose()?.map(Box::new);
        Ok(Inspection { backend: self.document.backend.clone(), environment: environment.clone(), readers, holders, state })
    }

    pub async fn history(&self, environment: Name, limit: Option<NonZero<usize>>) -> Result<History, DeploymentError> {
        let state = self.observed(&environment).await?.snapshot.unwrap_or_default();
        Ok(History { environment, revisions: state.releases.history().take(limit.map_or(usize::MAX, NonZero::get)).collect() })
    }

    pub async fn authority(&self, environment: &Name) -> Result<Certificates, DeploymentError> {
        let reason = "has no certificate authority of its own yet. `apply` makes one for the first private route or server whose certificate no public authority issues";
        let trust = self.observed(environment).await?.snapshot.and_then(|state| state.trust);
        let trust = trust.ok_or_else(|| refused(&Segment::Environment(environment.clone()).into(), reason))?;
        Ok(Certificates { certificates: trust.bundle() })
    }

    pub async fn unlock(&self, environment: &Name, addresses: &[Address]) -> Result<ClaimRemoval, DeploymentError> {
        let scope = match addresses {
            [] => Scope::everything(),
            [_, ..] => Scope::write(addresses),
        };
        let unlocking = self.run.bounded(async || {
            let store = self.stored(environment, ClaimStore::unread).await?;
            Ok::<_, DeploymentError>(store.environment(environment).take_over(&scope).await?)
        });
        Ok(ClaimRemoval { environment: environment.clone(), addresses: addresses.to_vec(), removed: unlocking.await? })
    }

    async fn observed(&self, environment: &Name) -> Result<Observation, DeploymentError> {
        self.run.bounded(async || Ok(self.stored(environment, ClaimStore::declared).await?.inspect(environment).await?)).await
    }

    async fn stored(&self, name: &Name, open: impl AsyncFnOnce(&Document, &Host, Option<&Environment>) -> Result<ClaimStore, DeploymentError>) -> Result<ClaimStore, DeploymentError> {
        match (name.as_ref(), self.document.environments.find(name)) {
            (LOCAL, _) => Ok(ClaimStore::local(self.document, self.host)),
            (_, Some(declared)) => open(self.document, self.host, Some(declared)).await,
            (_, None) => {
                let store = open(self.document, self.host, preview::index_environment(self.document)).await?;
                let previews = store.previews();
                Ok(if previews.environment(name).location().await?.is_some() { previews } else { store })
            }
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use adoption::Adoption;
pub use partitions::{Partition, Rewrite, Rewritten};
pub use settlement::{Recovery, Requests, Settlement};
