use core::{fmt::Debug, net::IpAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::IpNet;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Deadline, Limits, Mutations, ObjectReference, ProviderError, Status, Supplier, uncontended};
use zirbana_firewall::FirewallError;
use zirbana_machine::{Machine, MachineError};

use crate::access::{Connection, Rules};
use crate::isolation::Isolation;
use crate::peers::Peer;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[async_trait]
pub(crate) trait Driver: Debug + Send + Sync {
    async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError>;

    async fn enroll(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError>;

    async fn observe(&self, machine: &Machine) -> Result<Membership, MeshError>;

    async fn withdraw(&self, request: Uuid, member: Option<&ObjectReference>, machine: Option<&Machine>) -> Result<Departure, MeshError>;

    fn isolation(&self, Membership { interface, addresses, ranges, .. }: &Membership) -> Isolation {
        Isolation { interface: interface.clone(), addresses: addresses.iter().copied().map(IpNet::from).collect(), ranges: ranges.clone() }
    }

    fn supplier(&self) -> Option<&dyn Supplier<Peer>> { None }

    async fn revise(&self, _: Uuid, _: &BTreeSet<Connection>) -> Result<Revision<'_>, ProviderError> { Ok(Revision::default()) }
}

#[derive(Debug, Default)]
pub(crate) struct Revision<'network> {
    pub(crate) rules: Rules,
    pub(crate) write: Option<Mutations<'network>>,
}

#[derive(Debug, Clone)]
pub struct Mesh(Arc<dyn Driver>);

impl<Network: Driver + 'static> From<Network> for Mesh {
    fn from(network: Network) -> Self { Self(Arc::new(network)) }
}

impl Mesh {
    // --- [MEMBERS]

    pub async fn prerequisites(&self) -> Result<BTreeSet<Prerequisite>, MeshError> { self.0.prerequisites().await }

    pub async fn join(&self, machine: &Machine, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError> {
        let deadline = Deadline::after(enrollment.within);
        let membership = self.0.enroll(machine, enrollment).await?;
        match self.0.isolation(&membership).install(machine, enrollment.request, deadline.left()).await {
            Ok(()) => Ok(membership),
            Err(source) => Err(MeshError::Exposed { membership: Box::new(membership), source: Some(Box::new(source)) }),
        }
    }

    pub async fn observe(&self, machine: &Machine, request: Uuid) -> Result<Membership, MeshError> {
        let membership = self.0.observe(machine).await?;
        let is_isolated = self.0.isolation(&membership).is_installed(machine, request).await?;
        if is_isolated { Ok(membership) } else { Err(MeshError::Exposed { membership: Box::new(membership), source: None }) }
    }

    pub async fn leave(&self, request: Uuid, membership: Option<&Membership>, machine: Option<&Machine>) -> Result<Departure, MeshError> {
        let departure = self.0.withdraw(request, membership.map(|membership| &membership.member), machine).await?;
        if let Some(machine) = machine {
            Isolation::remove(machine, request).await?;
        }
        Ok(departure)
    }

    // --- [ACCESS]

    pub fn peers(&self) -> Option<&dyn Supplier<Peer>> { self.0.supplier() }

    pub async fn compare(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError> { Ok(self.0.revise(owner, connections).await?.rules) }

    pub async fn reconcile(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError> {
        let revise = async || -> Result<Rules, ProviderError> {
            let Revision { rules, write } = self.0.revise(owner, connections).await?;
            let Some(write) = write else { return Ok(rules) };
            write.await?;
            Ok(Rules { missing: BTreeSet::new(), obsolete: BTreeSet::new(), ..rules })
        };
        uncontended(Limits::default(), Status::Changed, revise).await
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Detachment {
    #[display("it has not joined")]
    Absent,
    #[display("it is a member of {_0} and has to leave that first")]
    Elsewhere(String),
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
    #[error("`{host}` has no address in the network, as {reason}")]
    Detached { host: String, member: Option<Box<ObjectReference>>, reason: Detachment },
    #[error("`{}` is a member of the network, and other interfaces of its host still carry its addresses there", membership.name)]
    Exposed { membership: Box<Membership>, source: Option<Box<FirewallError>> },
    #[error("the network has no member `{host}`")]
    Undeclared { host: String },
    #[error("nothing connects to `{host}`")]
    Unreachable { host: String },
}

impl MeshError {
    #[cfg(any(feature = "netbird", feature = "tailscale", feature = "wireguard"))]
    pub(crate) fn detached(host: impl Into<String>, member: Option<ObjectReference>, reason: Detachment) -> Self { Self::Detached { host: host.into(), member: member.map(Box::new), reason } }

    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Provider(source) => source.kind(),
            Self::Machine(source) => source.kind(),
            Self::Firewall(source) => source.kind(),
            Self::Exposed { source: Some(source), .. } => source.kind(),
            #[cfg(feature = "wireguard")]
            Self::Service(source) => source.kind(),
            Self::Unreachable { .. } => ErrorKind::HostUnreachable,
            Self::Detached { reason: Detachment::Absent | Detachment::Elsewhere(_), .. } | Self::Undeclared { .. } => ErrorKind::InvalidInput,
            Self::Detached { .. } | Self::Exposed { source: None, .. } => ErrorKind::AddrNotAvailable,
        }
    }
}
