use core::net::IpAddr;
use std::collections::BTreeSet;

use ipnet::IpNet;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use itertools::Itertools;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use uuid::Uuid;
#[cfg(any(feature = "azure", feature = "google"))]
use zirbana_accounts::Progress;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use zirbana_accounts::{Provider, ProviderError};

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use crate::networks::{Network, Networks, is_same};
#[cfg(all(feature = "aws", any(feature = "azure", feature = "google")))]
use crate::operations::foreign;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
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
    pub inherited: BTreeSet<IpNet>,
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

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
macro_rules! dispatch {
    ($routes:expr, $provider:ident => $operation:expr) => {
        match $routes {
            #[cfg(feature = "aws")]
            Self::Aws($provider) => $operation,
            #[cfg(feature = "azure")]
            Self::Azure($provider) => $operation,
            #[cfg(feature = "google")]
            Self::Google($provider) => $operation,
        }
    };
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
#[derive(Debug)]
#[non_exhaustive]
pub enum Routes {
    #[cfg(feature = "aws")]
    Aws(aws::Routes),
    #[cfg(feature = "azure")]
    Azure(azure::Routes),
    #[cfg(feature = "google")]
    Google(google::Routes),
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
impl Routes {
    #[must_use]
    pub fn of(networks: &Networks, network: &Network, subnet: &Network, owner: &str) -> Option<Self> {
        match networks {
            _ if !subnet.ready => None,
            #[cfg(feature = "aws")]
            Networks::Aws(networks) => Some(Self::Aws(aws::Routes { networks: networks.clone(), network: network.id.clone(), subnet: subnet.id.clone(), owner: owner.to_owned() })),
            #[cfg(feature = "azure")]
            Networks::Azure(networks) => Some(Self::Azure(azure::Routes { networks: networks.clone(), network: network.id.clone(), subnet: subnet.id.clone(), owner: owner.to_owned() })),
            #[cfg(feature = "digitalocean")]
            Networks::Digitalocean(_) => None,
            #[cfg(feature = "google")]
            Networks::Google(networks) => Some(Self::Google(google::Routes {
                networks: networks.clone(),
                network: network.id.clone(),
                subnet: subnet.id.clone(),
                owner: owner.to_owned(),
                tag: format!("n-{}", subnet.identity),
            })),
        }
    }

    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
        }
    }

    pub async fn read(&self) -> Result<RouteTable, ProviderError> { dispatch!(self, routes => routes.read().await) }

    pub async fn update(&self, table: Option<&TableIdentity>, change: RouteChange<'_>, request: Uuid) -> Result<Outcome<Option<Route>>, ProviderError> {
        dispatch!(self, routes => routes.update(table, change, request).await)
    }

    pub async fn next_hop(&self, machine: Machine<'_>, gateway: &Network, destination: IpNet) -> Result<NextHop, ProviderError> {
        let refused = |reason| ProviderError::configuration(self.provider(), machine.id, reason);
        let subnet = dispatch!(self, routes => routes.subnet.as_str());
        (gateway.ready && !is_same(self.provider(), &gateway.id, subnet)).ok_or_else(|| refused("the gateway must sit in another ready subnet"))?;
        let prefix = gateway
            .prefixes
            .iter()
            .copied()
            .filter(|prefix| prefix.addr().is_ipv4() == destination.addr().is_ipv4())
            .exactly_one()
            .map_err(|_| refused("the gateway subnet needs one prefix of the destination's address family"))?;
        dispatch!(self, routes => routes.next_hop(machine, &gateway.id, prefix).await)
    }

    #[cfg(any(feature = "azure", feature = "google"))]
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Err(foreign(Provider::Aws, operation)),
            #[cfg(feature = "azure")]
            Self::Azure(routes) => routes.networks.status(operation).await,
            #[cfg(feature = "google")]
            Self::Google(routes) => routes.networks.status(operation).await,
        }
    }
}

#[cfg(any(feature = "aws", feature = "azure"))]
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum Tables<'routes> {
    #[cfg(feature = "aws")]
    Aws(&'routes aws::Routes),
    #[cfg(feature = "azure")]
    Azure(&'routes azure::Routes),
}

#[cfg(any(feature = "aws", feature = "azure"))]
impl<'routes> TryFrom<&'routes Routes> for Tables<'routes> {
    type Error = ProviderError;

    fn try_from(routes: &'routes Routes) -> Result<Self, Self::Error> {
        match routes {
            #[cfg(feature = "aws")]
            Routes::Aws(routes) => Ok(Self::Aws(routes)),
            #[cfg(feature = "azure")]
            Routes::Azure(routes) => Ok(Self::Azure(routes)),
            #[cfg(feature = "google")]
            Routes::Google(routes) => Err(ProviderError::configuration(Provider::Google, &routes.owner, "routes apply to network tags in place of route tables")),
        }
    }
}

#[cfg(any(feature = "aws", feature = "azure"))]
impl Tables<'_> {
    pub async fn create(self, request: Uuid) -> Result<Outcome<TableIdentity>, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(routes) => routes.create_table(request).await.map(Outcome::Ready),
            #[cfg(feature = "azure")]
            Self::Azure(routes) => routes.create_table(request).await,
        }
    }

    pub async fn attach(self, table: &TableIdentity, request: Uuid) -> Result<Outcome<TableAttachment>, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(routes) => routes.attach_table(table, request).await.map(Outcome::Ready),
            #[cfg(feature = "azure")]
            Self::Azure(routes) => routes.attach_table(table, request).await,
        }
    }

    pub async fn detach(self, attachment: &TableAttachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(routes) => routes.detach_table(attachment, request).await.map(|()| None),
            #[cfg(feature = "azure")]
            Self::Azure(routes) => routes.detach_table(attachment, request).await,
        }
    }

    pub async fn delete(self, table: &TableIdentity, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(routes) => routes.delete_table(table, request).await.map(|()| None),
            #[cfg(feature = "azure")]
            Self::Azure(routes) => routes.delete_table(table, request).await,
        }
    }
}
