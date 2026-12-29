use std::collections::BTreeMap;
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::grant::Terms;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, RecordedAddress};
use zirbana::resource::connection::Property;
use zirbana_placement::reach::Host;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Environment, Holder, Readers, Scope, Sealed, StateFailure, StateKey};

use super::reach::Server;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::operator::Operator;
use crate::state::clients::Credential;
use crate::state::grants::Permit;
use crate::state::{state_key, stored};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = ".exchange";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PUBLICATIONS]

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Publication {
    pub readers: Option<Readers>,
    pub machines: BTreeMap<Name, Host>,
    pub at: Option<Timestamp>,
    pub contracts: BTreeMap<Uuid, Contract>,
    pub uses: BTreeMap<Address, BTreeMap<RecordedAddress, Usage>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Contract {
    pub identity: Uuid,
    pub object: Address,
    pub terms: Terms,
    pub values: BTreeMap<Property, String>,
    pub server: Option<Server>,
    pub consumers: BTreeMap<EnvironmentAddress, Admission>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Admission {
    pub permit: Permit,
    pub issued: Option<Issued>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Usage {
    pub generation: Option<Uuid>,
    pub on: BTreeMap<Name, usize>,
    pub reserved_connections: u32,
}

impl Usage {
    pub(super) fn joined(self, other: Self) -> Self {
        let generation = match (self.on.is_empty(), other.on.is_empty()) {
            (true, _) => other.generation,
            (false, true) => self.generation,
            (false, false) => self.generation.filter(|generation| other.generation == Some(*generation)),
        };
        let on = self.on.into_iter().chain(other.on).into_grouping_map().max().into_iter().collect();
        Self { generation, on, reserved_connections: self.reserved_connections.max(other.reserved_connections) }
    }
}

// --- [CREDENTIALS]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Issued {
    pub generation: Uuid,
    pub credential: Sealed<Credential>,
}

// --- [STORES]

#[derive(Debug, Clone)]
pub(crate) struct Exchange {
    pub own: EnvironmentAddress,
    pub readers: Option<Readers>,
    key: Option<Arc<StateKey>>,
    partitions: Environment,
    holder: Holder,
}

impl Exchange {
    pub(super) async fn open(operator: &Operator<'_>, named: &zirbana::environment::Environment) -> Result<Self, DeploymentError> {
        let Operator { document, host, .. } = operator;
        let held = Secrets::exchange(document, Some(named), host).await?;
        let key = match (&document.state, &document.exchange) {
            (Some(store), _) => Some(state_key(&Secrets::state(document, Some(named), host).await?, store)?),
            (None, Some(store)) => Some(state_key(&held, store)?),
            (None, None) => None,
        };
        let shared = operator.store().await?.environment(named.id.name()).readers().await?;
        Ok(Self {
            own: EnvironmentAddress { backend: document.backend.clone(), environment: named.id.clone() },
            readers: shared.or_else(|| key.as_ref().map(|key| key.readers().clone())),
            key: key.map(Arc::new),
            partitions: Environment { store: stored(document.exchange.as_ref().or(document.state.as_ref()), host, &held).await?, root: Path::from(ROOT), .. },
            holder: host.claimant("exchange grants"),
        })
    }

    fn partition(&self, of: &EnvironmentAddress) -> Environment { self.partitions.partition(of.backend.as_ref()).partition(of.environment.name().as_ref()) }

    pub(super) async fn read(&self, of: &EnvironmentAddress) -> Result<Publication, StateFailure> {
        let published = self.partition(of).inspect::<EnvironmentAddress, Publication>().await?;
        Ok(published.state.get(of).cloned().unwrap_or_default())
    }

    pub(super) async fn publish(&self, change: impl FnOnce(Publication) -> Result<Publication, StateFailure>) -> Result<(), StateFailure> {
        let partition = self.partition(&self.own);
        let claim = partition.claim_until::<EnvironmentAddress, Publication>(Scope::everything(), &self.holder, sleep(2 * partition.lease)).await?;
        let publishing = claim.update(|draft| {
            let held = draft.get(&self.own).cloned().unwrap_or_default();
            let next = Publication { readers: self.readers.clone(), ..change(held.clone())? };
            if Fingerprint::of(&held)? == Fingerprint::of(&next)? { Ok(()) } else { draft.set(self.own.clone(), Some(Publication { at: Some(Timestamp::now()), ..next })) }
        });
        let published = publishing.await;
        published.and(claim.release().await)
    }

    // --- [CREDENTIALS]

    pub(super) const fn is_open_to(&self, consumer: &Publication) -> bool { self.readers.is_none() || consumer.readers.is_some() }

    pub(super) fn issue(&self, (generation, credential): (Uuid, &Credential), consumer: &Publication, former: Option<&Issued>) -> Result<Option<Issued>, StateFailure> {
        let readers = match (&self.readers, &consumer.readers) {
            (Some(ours), Some(theirs)) => Some(ours | theirs),
            (Some(_), None) => return Ok(former.cloned()),
            (None, _) => None,
        };
        let issued = former.filter(|issued| issued.generation == generation && issued.credential.readers() == readers.as_ref());
        issued.map_or_else(|| Ok(Issued { generation, credential: Sealed::new(credential, readers)? }), |issued| Ok(issued.clone())).map(Some)
    }

    pub(super) fn open_credential(&self, issued: &Issued) -> Result<Credential, StateFailure> { issued.credential.open(self.key.as_deref()) }
}
