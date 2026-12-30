use core::{fmt::Debug, net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::IpNet;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, ProviderError};
use zirbana_firewall::FirewallError;
use zirbana_machine::{Machine, MachineError};

use crate::isolation::Isolation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[async_trait]
pub(crate) trait Driver: Debug + Send + Sync {
    async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError>;

    async fn enroll(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError>;

    async fn observe(&self, machine: &Machine) -> Result<Presence, MeshError>;

    async fn withdraw(&self, request: Uuid, member: Option<&ObjectReference>, machine: Option<&Machine>) -> Result<Departure, MeshError>;

    fn isolation(&self, Membership { interface, addresses, ranges, .. }: &Membership) -> Isolation {
        Isolation { interface: interface.clone(), addresses: addresses.iter().copied().map(IpNet::from).collect(), ranges: ranges.clone() }
    }
}

#[derive(Debug, Clone)]
pub struct Mesh(Arc<dyn Driver>);

impl<Network: Driver + 'static> From<Network> for Mesh {
    fn from(network: Network) -> Self { Self(Arc::new(network)) }
}

impl Mesh {
    pub async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError> { self.0.prerequisites().await }

    pub async fn join(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError> {
        let deadline = Deadline::after(enrollment.within);
        let membership = self.0.enroll(machine, enrollment).await?;
        match self.0.isolation(&membership).install(machine, enrollment.request, deadline.left()).await {
            Ok(()) => Ok(membership),
            Err(source) => Err(MeshError::Exposed { membership: Box::new(membership), source }),
        }
    }

    pub async fn observe(&self, machine: &Machine, request: Uuid) -> Result<Presence, MeshError> {
        match self.0.observe(machine).await? {
            Presence::Attached(membership) => {
                let is_isolated = self.0.isolation(&membership).is_installed(machine, request).await?;
                Ok(if is_isolated { Presence::Attached(membership) } else { Presence::Exposed(membership) })
            }
            presence => Ok(presence),
        }
    }

    pub async fn leave(&self, request: Uuid, membership: Option<&Membership>, machine: Option<&Machine>) -> Result<Departure, MeshError> {
        let departure = self.0.withdraw(request, membership.map(|membership| &membership.member), machine).await?;
        if let Some(machine) = machine {
            Isolation::remove(machine, request).await?;
        }
        Ok(departure)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Enrollment<'machine> {
    pub request: Uuid,
    pub name: &'machine str,
    pub within: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[non_exhaustive]
pub enum Prerequisite {
    #[display("a group named `{_0}`")]
    Group(String),
    #[display("an entry for `{_0}` under `tagOwners` in the policy file")]
    TagOwner(String),
    #[display("a tag, as the login of a device without one expires")]
    Tag,
    #[display("a relay, as neither `{one}` nor `{other}` has an address that the other reaches")]
    Unconnected { one: String, other: String },
    #[display("the addresses from which `{_0}` calls the internet, so that the others admit it alone")]
    Egress(String),
}

// --- [MEMBERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Membership {
    pub member: ObjectReference,
    pub name: String,
    pub interface: String,
    pub addresses: NEBTreeSet<IpAddr>,
    pub ranges: BTreeSet<IpNet>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presence {
    Absent,
    Elsewhere { network: String },
    Detached { member: Option<ObjectReference>, reason: Detachment },
    Exposed(Membership),
    Attached(Membership),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Detachment {
    #[display("its client has not connected yet")]
    Starting,
    #[display("its client is stopped")]
    Stopped,
    #[display("the network does not list its address")]
    Unlisted,
    #[display("the network has not approved it")]
    Unapproved,
}

#[derive(Debug, Default)]
#[must_use]
pub struct Departure {
    pub unheard: BTreeMap<String, MeshError>,
    pub shared_by: BTreeSet<Uuid>,
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MeshError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Firewall(#[from] FirewallError),
    #[cfg(feature = "wireguard")]
    #[error(transparent)]
    Service(#[from] zirbana_service_manager::ServiceError),
    #[error("`{host}` is a member of {network}. End that membership first")]
    Elsewhere { host: String, network: String },
    #[error("`{host}` has no address in the network, as {reason}")]
    Detached { host: String, reason: Detachment },
    #[error("`{}` is a member of the network, and other interfaces of its host still carry its addresses there", membership.name)]
    Exposed { membership: Box<Membership>, source: FirewallError },
    #[error("`{member}` has not joined the network")]
    Absent { member: String },
    #[error("the network has no member `{member}`")]
    Undeclared { member: String },
    #[error("nothing connects to `{member}`")]
    Unreachable { member: String },
}

impl MeshError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Provider(source) => source.kind(),
            Self::Machine(source) => source.kind(),
            Self::Firewall(source) | Self::Exposed { source, .. } => source.kind(),
            #[cfg(feature = "wireguard")]
            Self::Service(source) => source.kind(),
            Self::Unreachable { .. } => ErrorKind::HostUnreachable,
            Self::Detached { .. } => ErrorKind::AddrNotAvailable,
            Self::Absent { .. } | Self::Elsewhere { .. } | Self::Undeclared { .. } => ErrorKind::InvalidInput,
        }
    }
}
