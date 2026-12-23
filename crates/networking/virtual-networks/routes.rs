use core::net::IpAddr;
use std::collections::BTreeSet;

use ipnet::IpNet;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[cfg(any(feature = "azure", feature = "google"))]
use zirbana_accounts::Progress;
use zirbana_accounts::{Provider, ProviderError};

use crate::networks::{Network, Networks, is_same};
#[cfg(all(any(feature = "azure", feature = "google"), any(feature = "aws", feature = "digitalocean")))]
use crate::operations::foreign;
use crate::operations::{Operation, Outcome};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteTable {
    pub managed: Option<TableIdentity>,
    pub attached: Option<TableAttachment>,
    pub routes: BTreeSet<Route>,
    pub inherited: BTreeSet<Route>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableIdentity {
    pub id: String,
    pub identity: String,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableAttachment {
    pub table: String,
    pub identity: String,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Route {
    pub destination: IpNet,
    pub id: String,
    pub identity: String,
    pub revision: Option<String>,
    pub next_hop: Option<NextHop>,
    pub managed: bool,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum NextHop {
    Interface(String),
    Address(IpAddr),
    Machine(String),
    NatGateway(String),
    Peering(String),
}

#[derive(Debug, Clone, Copy)]
pub struct RouteChange<'route> {
    pub destination: IpNet,
    pub next_hop: Option<&'route NextHop>,
    pub previous: Option<&'route Route>,
}

#[derive(Debug, Clone, Copy)]
pub struct Machine<'identity> {
    pub id: &'identity str,
    pub identity: &'identity str,
    pub zone: Option<&'identity str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpForwarding {
    pub interface: String,
    pub enabled: bool,
}

macro_rules! dispatch {
    ($routes:expr, $provider:ident => $operation:expr) => {
        match $routes {
            #[cfg(feature = "aws")]
            Self::Aws($provider) => $operation,
            #[cfg(feature = "azure")]
            Self::Azure($provider) => $operation,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean($provider) => $operation,
            #[cfg(feature = "google")]
            Self::Google($provider) => $operation,
        }
    };
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Routes {
    #[cfg(feature = "aws")]
    Aws(aws::Routes),
    #[cfg(feature = "azure")]
    Azure(azure::Routes),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Routes),
    #[cfg(feature = "google")]
    Google(google::Routes),
}

impl Routes {
    #[must_use]
    pub fn of(networks: &Networks, network: &Network, subnet: &Network, owner: &str) -> Self {
        let (network, id) = (network.id.clone(), subnet.id.clone());
        match (networks, owner.to_owned()) {
            #[cfg(feature = "aws")]
            (Networks::Aws(networks), owner) => Self::Aws(aws::Routes { networks: networks.clone(), network, subnet: id, owner }),
            #[cfg(feature = "azure")]
            (Networks::Azure(networks), owner) => Self::Azure(azure::Routes { networks: networks.clone(), network, subnet: id, owner }),
            #[cfg(feature = "digitalocean")]
            (Networks::Digitalocean(networks), _) => Self::Digitalocean(digitalocean::Routes { client: networks.client.clone(), network, subnet: id }),
            #[cfg(feature = "google")]
            (Networks::Google(networks), owner) => Self::Google(google::Routes { networks: networks.clone(), network, subnet: id, owner, tag: format!("n-{}", subnet.identity) }),
        }
    }

    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
        }
    }

    #[must_use]
    pub const fn repeats_creation(&self) -> bool { !matches!(self.provider(), Provider::Digitalocean) }

    #[must_use]
    pub const fn has_tables(&self) -> bool { matches!(self.provider(), Provider::Aws | Provider::Azure) }

    #[must_use]
    pub const fn attaches(&self) -> bool { !matches!(self.provider(), Provider::Digitalocean) }

    pub async fn read(&self) -> Result<RouteTable, ProviderError> { dispatch!(self, routes => routes.read().await) }

    pub fn check(&self, table: &RouteTable, destinations: &BTreeSet<IpNet>) -> Result<(), ProviderError> {
        let is_kept = match (&table.attached, &table.managed) {
            (Some(held), managed) => managed.as_ref().is_some_and(|managed| is_same(self.provider(), &managed.id, &held.table)),
            (None, _) => !self.has_tables() || table.inherited.iter().all(|route| destinations.contains(&route.destination)),
        };
        is_kept.ok_or_else(|| self.refused("the subnet's existing route table or inherited routes would be replaced"))
    }

    pub async fn update(&self, table: Option<&TableIdentity>, change: RouteChange<'_>, request: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        dispatch!(self, routes => routes.update(table, change, request).await)
    }

    pub async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        dispatch!(self, routes => routes.next_hop(machine, gateway, destination).await)
    }

    // --- [ATTACHMENTS]

    pub async fn create_table(&self, request: Uuid) -> Result<Outcome<TableIdentity>, ProviderError> {
        match (self, request) {
            #[cfg(feature = "aws")]
            (Self::Aws(routes), request) => routes.create_table(request).await.map(Outcome::Ready),
            #[cfg(feature = "azure")]
            (Self::Azure(routes), request) => routes.create_table(request).await,
            #[cfg(any(feature = "digitalocean", feature = "google"))]
            _ => Err(self.refused("the subnet's routes need no route table")),
        }
    }

    pub async fn attachment(&self, table: &RouteTable, machines: &[Machine<'_>]) -> Result<Option<TableAttachment>, ProviderError> {
        match (self, table, machines) {
            #[cfg(feature = "google")]
            (Self::Google(routes), _, machines) => routes.attachment(machines).await,
            #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean"))]
            _ => Ok(table.attached.clone().map(|held| {
                let is_managed = table.managed.as_ref().is_some_and(|table| is_same(self.provider(), &table.id, &held.table));
                TableAttachment { ready: held.ready && is_managed, ..held }
            })),
        }
    }

    pub async fn attach(&self, table: Option<&TableIdentity>, machines: &[Machine<'_>], request: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        match (self, table, machines, request) {
            #[cfg(feature = "aws")]
            (Self::Aws(routes), Some(table), _, request) => routes.attach_table(table, request).await.map(Outcome::Ready),
            #[cfg(feature = "azure")]
            (Self::Azure(routes), Some(table), _, request) => routes.attach_table(table, request).await,
            #[cfg(feature = "google")]
            (Self::Google(routes), _, machines, request) => routes.attach(machines, request).await,
            #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean"))]
            _ => Err(self.refused("the subnet's routes attach to no route table")),
        }
    }

    pub async fn detach_table(&self, attachment: &TableAttachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match (self, attachment, request) {
            #[cfg(feature = "aws")]
            (Self::Aws(routes), attachment, request) => routes.detach_table(attachment, request).await.map(|()| None),
            #[cfg(feature = "azure")]
            (Self::Azure(routes), attachment, request) => routes.detach_table(attachment, request).await,
            #[cfg(any(feature = "digitalocean", feature = "google"))]
            _ => Ok(None),
        }
    }

    pub async fn delete_table(&self, table: &TableIdentity, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match (self, table, request) {
            #[cfg(feature = "aws")]
            (Self::Aws(routes), table, request) => routes.delete_table(table, request).await.map(|()| None),
            #[cfg(feature = "azure")]
            (Self::Azure(routes), table, request) => routes.delete_table(table, request).await,
            #[cfg(any(feature = "digitalocean", feature = "google"))]
            _ => Ok(None),
        }
    }

    // --- [GATEWAYS]

    pub async fn ip_forwarding(&self, machine: Machine<'_>) -> Result<Option<IpForwarding>, ProviderError> {
        match (self, machine) {
            #[cfg(feature = "aws")]
            (Self::Aws(routes), machine) => routes.ip_forwarding(machine).await.map(Some),
            #[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
            _ => Ok(None),
        }
    }

    pub async fn set_ip_forwarding(&self, machine: Machine<'_>, expected: &IpForwarding, enabled: bool) -> Result<IpForwarding, ProviderError> {
        match (self, expected, enabled) {
            #[cfg(feature = "aws")]
            (Self::Aws(routes), expected, enabled) => routes.set_ip_forwarding(machine, expected, enabled).await,
            #[cfg(any(feature = "azure", feature = "digitalocean", feature = "google"))]
            _ => Err(ProviderError::configuration(self.provider(), machine.id, "a machine forwards traffic from its creation alone")),
        }
    }

    // --- [PROGRESS]

    #[cfg(any(feature = "azure", feature = "google"))]
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match self {
            #[cfg(feature = "azure")]
            Self::Azure(routes) => routes.networks.status(operation).await,
            #[cfg(feature = "google")]
            Self::Google(routes) => routes.networks.status(operation).await,
            #[cfg(any(feature = "aws", feature = "digitalocean"))]
            _ => Err(foreign(self.provider(), operation)),
        }
    }

    fn refused(&self, reason: &'static str) -> ProviderError { ProviderError::configuration(self.provider(), dispatch!(self, routes => &routes.subnet), reason) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn gateway_prefix(provider: Provider, subnet: &str, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<IpNet, ProviderError> {
    let refused = |reason| ProviderError::configuration(provider, machine.id, reason);
    (gateway.ready && !is_same(provider, &gateway.id, subnet)).ok_or_else(|| refused("the gateway must sit in another ready subnet"))?;
    let family = |prefix: &IpNet| prefix.addr().is_ipv4() == destination.addr().is_ipv4();
    gateway.prefixes.iter().copied().filter(family).exactly_one().map_err(|_| refused("the gateway subnet needs one prefix of the destination's address family"))
}
