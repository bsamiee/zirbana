use core::fmt::Debug;
use core::net::IpAddr;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use crate::networks::{Network, Networks, Outcome};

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
    pub identity: String,
    pub table: String,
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

#[async_trait(?Send)]
pub trait RouteProvider: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn subnet(&self) -> &str;

    fn has_tables(&self) -> bool { false }

    fn attaches(&self) -> bool { true }

    async fn read(&self) -> Result<RouteTable, ProviderError>;

    async fn put(&self, table: Option<&TableIdentity>, current: Option<&Route>, destination: IpNet, next_hop: &NextHop, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn remove(&self, table: Option<&TableIdentity>, route: &Route, request: Uuid) -> Result<Option<Operation>, ProviderError>;

    async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError>;

    async fn create_table(&self, _: Uuid) -> Result<Outcome<TableIdentity>, ProviderError> { Err(self.refused("the subnet's routes need no route table")) }

    async fn attachment(&self, table: &RouteTable, _: &[Machine<'_>]) -> Result<Option<TableAttachment>, ProviderError> {
        let is_managed = |held: &TableAttachment| table.managed.as_ref().is_some_and(|managed| managed.id == held.table);
        Ok(table.attached.clone().map(|held| TableAttachment { ready: held.ready && is_managed(&held), ..held }))
    }

    async fn attach(&self, _: Option<&TableIdentity>, _: &[Machine<'_>], _: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        Err(self.refused("the subnet's routes attach to no route table"))
    }

    async fn detach_table(&self, _: &TableAttachment, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    async fn delete_table(&self, _: &TableIdentity, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }

    async fn ip_forwarding(&self, _: Machine<'_>) -> Result<Option<IpForwarding>, ProviderError> { Ok(None) }

    async fn set_ip_forwarding(&self, machine: Machine<'_>, _: &IpForwarding, _: bool) -> Result<(), ProviderError> {
        Err(ProviderError::configuration(self.provider(), machine.id, "a machine forwards traffic from its creation alone"))
    }

    fn refused(&self, reason: &'static str) -> ProviderError { ProviderError::configuration(self.provider(), self.subnet(), reason) }
}

#[derive(Debug, Clone)]
pub struct Routes {
    networks: Networks,
    provider: Arc<dyn RouteProvider>,
}

impl Routes {
    #[must_use]
    pub fn of(networks: &Networks, network: &Network, subnet: &Network, owner: &str) -> Self { Self { networks: networks.clone(), provider: networks.0.routes(network, subnet, owner) } }

    #[must_use]
    pub fn provider(&self) -> Provider { self.networks.provider() }

    #[must_use]
    pub fn has_tables(&self) -> bool { self.provider.has_tables() }

    #[must_use]
    pub fn attaches(&self) -> bool { self.provider.attaches() }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.networks.status(operation).await }

    pub async fn read(&self) -> Result<RouteTable, ProviderError> { self.provider.read().await }

    pub fn check(&self, table: &RouteTable, destinations: &BTreeSet<IpNet>) -> Result<(), ProviderError> {
        let is_kept = match (&table.attached, &table.managed) {
            (Some(held), managed) => managed.as_ref().is_some_and(|managed| managed.id == held.table),
            (None, _) => !self.has_tables() || table.inherited.iter().all(|route| destinations.contains(&route.destination)),
        };
        is_kept.ok_or_else(|| self.provider.refused("the subnet's existing route table or inherited routes would be replaced"))
    }

    pub async fn update(&self, table: Option<&TableIdentity>, change: RouteChange<'_>, request: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        let RouteChange { destination, next_hop, previous } = change;
        let observed = self.read().await?;
        let current = self.find(observed.routes, destination)?;
        (current.as_ref() == previous).ok_or_else(|| self.provider.refused("the route changed before the request"))?;
        current.as_ref().is_none_or(|route| route.managed).ok_or_else(|| self.provider.refused("the route belongs to another owner or to the network itself"))?;
        self.current_table(table, observed.managed.as_ref())?;
        let operation = match (&current, next_hop) {
            (None, None) => return Ok(Outcome::Ready(None)),
            (Some(route), Some(hop)) if route.ready && route.next_hop.as_ref() == Some(hop) => return Ok(Outcome::Ready(current)),
            (Some(route), None) => self.provider.remove(table, route, request).await?,
            (current, Some(hop)) => self.provider.put(table, current.as_ref(), destination, hop, request).await?,
        };
        match operation {
            Some(operation) => Ok(Outcome::Pending { resource: destination.to_string(), operation }),
            None => self.read().await.and_then(|updated| self.find(updated.routes, destination)).map(Outcome::Ready).map_err(ProviderError::unconfirmed),
        }
    }

    fn find(&self, routes: BTreeSet<Route>, destination: IpNet) -> Result<Option<Route>, ProviderError> {
        let found = routes.into_iter().filter(|route| route.destination == destination).at_most_one();
        found.map_err(|_| ProviderError::ambiguous(self.provider(), format_args!("{destination} of {}", self.provider.subnet())))
    }

    pub async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> { self.provider.next_hop(machine, gateway, destination).await }

    // --- [ATTACHMENTS]

    pub async fn create_table(&self, request: Uuid) -> Result<Outcome<TableIdentity>, ProviderError> {
        match self.read().await?.managed {
            Some(held) => Ok(Outcome::Ready(held)),
            None => self.provider.create_table(request).await,
        }
    }

    pub async fn attachment(&self, table: &RouteTable, machines: &[Machine<'_>]) -> Result<Option<TableAttachment>, ProviderError> { self.provider.attachment(table, machines).await }

    pub async fn attach(&self, table: Option<&TableIdentity>, machines: &[Machine<'_>], request: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        let before = self.read().await?;
        self.current_table(table, before.managed.as_ref())?;
        match (before.attached, table) {
            (Some(held), Some(table)) if held.table == table.id => Ok(Outcome::Ready(held)),
            (Some(_), _) => Err(self.provider.refused("the subnet already has another route table")),
            (None, _) => self.provider.attach(table, machines, request).await,
        }
    }

    pub async fn detach_table(&self, attachment: &TableAttachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let observed = self.read().await?;
        match (observed.attached, observed.managed) {
            (None, _) => Ok(None),
            (Some(held), Some(TableIdentity { id, .. })) if held == *attachment && id == held.table => self.provider.detach_table(&held, request).await,
            _ => Err(self.provider.refused("the managed route table attachment changed")),
        }
    }

    pub async fn delete_table(&self, table: &TableIdentity, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let observed = self.read().await?;
        match observed.managed {
            None => Ok(None),
            Some(held) if (&held.id, &held.identity) == (&table.id, &table.identity) && observed.attached.is_none_or(|attached| attached.table != held.id) =>
                self.provider.delete_table(&held, request).await,
            _ => Err(self.provider.refused("the managed route table changed or remains attached")),
        }
    }

    fn current_table(&self, expected: Option<&TableIdentity>, observed: Option<&TableIdentity>) -> Result<(), ProviderError> {
        let matches = expected.zip(observed).is_some_and(|(expected, observed)| observed.ready && (&observed.id, &observed.identity) == (&expected.id, &expected.identity));
        (!self.has_tables() || matches).ok_or_else(|| self.provider.refused("the route needs the observed managed route table"))
    }

    // --- [GATEWAYS]

    pub async fn ip_forwarding(&self, machine: Machine<'_>) -> Result<Option<IpForwarding>, ProviderError> { self.provider.ip_forwarding(machine).await }

    pub async fn set_ip_forwarding(&self, machine: Machine<'_>, expected: &IpForwarding, enabled: bool) -> Result<IpForwarding, ProviderError> {
        let refused = |reason| ProviderError::configuration(self.provider(), machine.id, reason);
        let before = self.ip_forwarding(machine).await?.filter(|before| before == expected).ok_or_else(|| refused("the interface or its forwarding changed"))?;
        if before.enabled == enabled {
            return Ok(before);
        }
        self.provider.set_ip_forwarding(machine, &before, enabled).await?;
        self.ip_forwarding(machine).await.and_then(|after| after.ok_or_else(|| refused("the interface is gone"))).map_err(ProviderError::unconfirmed)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
pub(crate) fn gateway_prefix(routes: &dyn RouteProvider, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<IpNet, ProviderError> {
    let refused = |reason| ProviderError::configuration(routes.provider(), machine.id, reason);
    (gateway.ready && gateway.id != routes.subnet()).ok_or_else(|| refused("the gateway must sit in another ready subnet"))?;
    let of_family = gateway.prefixes.iter().copied().filter(|prefix| prefix.addr().is_ipv4() == destination.addr().is_ipv4());
    of_family.exactly_one().map_err(|_| refused("the gateway subnet needs one prefix of the destination's address family"))
}
