use core::net::IpAddr;
use std::borrow::Cow;
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::network::{NetworkProvider, Subnet, VirtualNetwork};

use crate::account::{Accounts, Provider};
use crate::error::VendorsError;

// --- [IDENTITY] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub identity: String,
    pub prefixes: BTreeSet<IpNet>,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub provider: Provider,
    pub vpc: String,
    pub subnet: String,
    pub forwarding: bool,
}

// --- [REQUESTS] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct NetworkScope<'definition, 'secrets> {
    accounts: Accounts<'secrets>,
    declared: &'definition VirtualNetwork,
    provider: &'definition NetworkProvider,
    name: &'definition str,
}

#[derive(Debug)]
pub struct Segment<'definition, 'secrets, 'parent> {
    network: &'parent NetworkScope<'definition, 'secrets>,
    parent: &'parent Instance,
    declared: &'definition Subnet,
    name: String,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Provider(#[from] VendorsError),
    #[error("{provider} cannot use {resource}: {reason}")]
    Configuration { provider: Provider, resource: String, reason: &'static str },
    #[error("{provider} accepted {resource}; operation {receipt} has no visible resource yet")]
    Submitted { provider: Provider, resource: String, receipt: String },
    #[error("{provider} returned more than one native resource for {resource}")]
    Ambiguous { provider: Provider, resource: String },
    #[error("{provider} returned incomplete identity or address data for {resource}")]
    Incomplete { provider: Provider, resource: String },
}

impl<'definition, 'secrets> NetworkScope<'definition, 'secrets> {
    #[must_use]
    pub fn new(accounts: &Accounts<'secrets>, declared: &'definition VirtualNetwork, name: &'definition str) -> Option<Self> { declared.provider.as_ref().map(|provider| Self { accounts: accounts.scope(provider.credential_scope()), declared, provider, name }) }

    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self.provider {
            NetworkProvider::Aws { .. } => Provider::Aws,
            NetworkProvider::Azure { .. } => Provider::Azure,
            NetworkProvider::Digitalocean { .. } => Provider::Digitalocean,
            NetworkProvider::Google { .. } => Provider::Google,
        }
    }

    #[must_use]
    pub fn existing(&self) -> Option<&str> {
        match self.provider {
            NetworkProvider::Aws { existing, .. } | NetworkProvider::Azure { existing, .. } | NetworkProvider::Digitalocean { existing, .. } | NetworkProvider::Google { existing, .. } =>
                existing.as_deref(),
        }
    }

    pub async fn observe(&self) -> Result<Option<Instance>, Error> {
        let accounts = &self.accounts;
        let existing = self.existing();
        match self.provider {
            NetworkProvider::Aws { region, .. } => aws::observe(accounts, region, self.name, existing).await,
            NetworkProvider::Azure { subscription, resource_group, region, .. } => azure::observe(accounts, subscription, resource_group, region, self.name, existing).await,
            NetworkProvider::Digitalocean { region, .. } => digitalocean::observe(accounts, region, self.name, existing).await,
            NetworkProvider::Google { project, .. } => google::observe(accounts, project, self.name, existing).await,
        }
    }

    pub async fn create(&self, attempt: Uuid) -> Result<Instance, Error> {
        self.existing().is_none().ok_or_else(|| self.refuse("a recorded or explicitly selected network must be observed by identity"))?;
        let accounts = &self.accounts;
        match self.provider {
            NetworkProvider::Aws { region, .. } => aws::create(accounts, region, self.name, self.ipv4_prefix()?).await,
            NetworkProvider::Azure { subscription, resource_group, region, .. } => azure::create(accounts, subscription, resource_group, region, self.name, self.declared.blocks.iter().copied()).await,
            NetworkProvider::Digitalocean { region, .. } => digitalocean::create(accounts, region, self.name, self.digitalocean_prefix()?).await,
            NetworkProvider::Google { project, .. } => google::create(accounts, project, self.name, attempt).await,
        }
    }

    #[must_use]
    pub fn subnet<'parent>(&'parent self, parent: &'parent Instance, declared: &'definition Subnet) -> Segment<'definition, 'secrets, 'parent> {
        let name = route_name(self.name, declared.cidr);
        Segment { network: self, parent, declared, name }
    }

    #[must_use]
    pub fn matches(&self, instance: &Instance) -> bool {
        match self.provider() {
            Provider::Google => instance.prefixes.is_empty(),
            Provider::Digitalocean => instance.prefixes.iter().all(|prefix| self.declared.blocks.iter().any(|block| block.contains(prefix))),
            _ => self.declared.blocks.iter().copied().collect::<BTreeSet<_>>() == instance.prefixes,
        }
    }

    #[must_use]
    pub fn supports_creation(&self) -> bool {
        self.existing().is_some()
            || match self.provider() {
                Provider::Aws => self.ipv4_prefix().is_ok(),
                Provider::Digitalocean => self.digitalocean_prefix().is_ok(),
                _ => true,
            }
    }

    fn digitalocean_prefix(&self) -> Result<Ipv4Net, Error> {
        let candidates = self.declared.subnets.iter().map(|subnet| subnet.cidr);
        let supported = |range| match range {
            IpNet::V4(prefix) if (16..=28).contains(&prefix.prefix_len()) && prefix.network().is_private() => Some(prefix),
            _ => None,
        };
        match self.declared.subnets.is_empty() {
            true => self.declared.blocks.iter().copied().filter_map(supported).min(),
            false => candidates.filter_map(supported).min(),
        }
        .ok_or_else(|| self.refuse("the default subnet must use a private IPv4 range between /16 and /28"))
    }

    fn ipv4_prefix(&self) -> Result<Ipv4Net, Error> {
        let mut blocks = self.declared.blocks.iter();
        match (blocks.next(), blocks.next()) {
            (Some(IpNet::V4(prefix)), None) => Ok(*prefix),
            _ => Err(self.refuse("creation requires one IPv4 parent range")),
        }
    }

    fn refuse(&self, reason: &'static str) -> Error { Error::Configuration { provider: self.provider(), resource: self.declared.name.to_string(), reason } }
}

impl Segment<'_, '_, '_> {
    #[must_use]
    pub fn existing(&self) -> Option<&str> { self.declared.existing.as_deref() }

    #[must_use]
    pub fn observed_only(&self) -> bool { self.existing().is_some() || self.digitalocean_default().is_some() }

    pub fn routes<'account>(&'account self, observed: &'account Instance) -> Result<SubnetRoutes<'account>, Error> {
        match self.network.provider {
            NetworkProvider::Digitalocean { .. } => SubnetRoutes::digitalocean(&self.network.accounts, &self.parent.id, &observed.id),
            _ => Err(self.network.refuse("subnet-scoped routes have no supported driver")),
        }
    }

    #[must_use]
    pub fn cloud_routes<'account>(&'account self, observed: &'account Instance) -> Option<CloudRoutes<'account>> {
        CloudRoutes::new(self.network.provider, &self.network.accounts, &self.parent.id, observed, &self.name)
    }

    pub async fn observe(&self) -> Result<Option<Instance>, Error> {
        let accounts = &self.network.accounts;
        let (id, name, existing) = (self.parent.id.as_str(), self.name.as_str(), self.existing());
        match self.network.provider {
            NetworkProvider::Aws { region, .. } => aws::subnet(accounts, region, id, name, existing, self.declared.location.as_deref()).await,
            NetworkProvider::Azure { subscription, resource_group, .. } => azure::subnet(accounts, subscription, resource_group, id, name, existing).await,
            NetworkProvider::Digitalocean { region, .. } => digitalocean::subnet(accounts, region, id, name, existing, self.digitalocean_default()).await,
            NetworkProvider::Google { project, .. } => google::subnet(accounts, project, self.location()?, id, name, existing).await,
        }
    }

    pub async fn create(&self, attempt: Uuid) -> Result<Instance, Error> {
        (!self.observed_only()).ok_or_else(|| self.network.refuse("a selected or inherited subnet must be observed by identity"))?;
        let accounts = &self.network.accounts;
        let (id, name, cidr) = (self.parent.id.as_str(), self.name.as_str(), self.declared.cidr);
        match self.network.provider {
            NetworkProvider::Aws { region, .. } => aws::create_subnet(accounts, region, self.location()?, id, name, cidr).await,
            NetworkProvider::Azure { subscription, resource_group, .. } => azure::create_subnet(accounts, subscription, resource_group, id, name, cidr).await,
            NetworkProvider::Digitalocean { region, .. } => digitalocean::create_subnet(accounts, region, id, name, self.ipv4_prefix()?).await,
            NetworkProvider::Google { project, .. } => google::create_subnet(accounts, project, self.location()?, id, name, self.ipv4_prefix()?, attempt).await,
        }
    }

    #[must_use]
    pub fn matches(&self, instance: &Instance) -> bool { instance.prefixes == BTreeSet::from([self.declared.cidr]) }

    fn digitalocean_default(&self) -> Option<IpNet> { (self.network.provider() == Provider::Digitalocean).then(|| self.parent.prefixes.get(&self.declared.cidr).copied()).flatten() }

    fn location(&self) -> Result<&str, Error> { self.declared.location.as_deref().ok_or_else(|| self.network.refuse("a provider location is required for the subnet")) }

    fn ipv4_prefix(&self) -> Result<Ipv4Net, Error> {
        match self.declared.cidr {
            IpNet::V4(prefix) => Ok(prefix),
            IpNet::V6(_) => Err(self.network.refuse("subnet creation requires an IPv4 prefix")),
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod aws;
mod azure;
pub mod digitalocean;
mod google;
mod overlay;

pub use digitalocean::{Route, RouteTarget, SubnetRoutes};
pub use overlay::{Enrollment, EnrollmentId, Overlay, Peer, Policy};
// --- [OBSERVATIONS] --------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteTable {
    pub managed: Option<TableIdentity>,
    pub attached: Option<TableAttachment>,
    pub routes: BTreeSet<CloudRoute>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDestinationCheck {
    pub interface: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CloudRoute {
    pub destination: IpNet,
    pub id: String,
    pub identity: String,
    pub version: Option<String>,
    pub next_hop: Option<NextHop>,
    pub managed: bool,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum NextHop {
    Interface(String),
    Address(IpAddr),
}

#[derive(Debug, Clone, Copy)]
pub struct VirtualMachine<'identity> {
    pub reference: &'identity str,
    pub identity: &'identity str,
    pub zone: Option<&'identity str>,
}

// --- [SCOPE] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct CloudRoutes<'network> {
    accounts: &'network Accounts<'network>,
    location: RouteLocation<'network>,
    parent: &'network str,
    subnet: &'network str,
    owner: Cow<'network, str>,
}

#[derive(Debug)]
enum RouteLocation<'network> {
    Aws { region: &'network str },
    Azure { subscription: &'network str, resource_group: &'network str, region: &'network str },
    Google { project: &'network str },
}

impl<'network> CloudRoutes<'network> {
    pub(super) fn new(provider: &'network NetworkProvider, accounts: &'network Accounts<'network>, parent: &'network str, subnet: &'network Instance, owner: &'network str) -> Option<Self> {
        let (location, owner) = match provider {
            NetworkProvider::Aws { region, .. } => (RouteLocation::Aws { region }, Cow::Borrowed(owner)),
            NetworkProvider::Azure { subscription, resource_group, region, .. } =>
                (RouteLocation::Azure { subscription, resource_group, region }, Cow::Borrowed(owner)),
            NetworkProvider::Google { project, .. } => (RouteLocation::Google { project }, Cow::Owned(format!("n-{}", subnet.identity))),
            NetworkProvider::Digitalocean { .. } => return None,
        };
        Some(Self { accounts, location, parent, subnet: &subnet.id, owner })
    }

    #[must_use]
    pub fn scoped_to_instances(&self) -> bool { matches!(self.location, RouteLocation::Google { .. }) }

    pub async fn observe(&self) -> Result<RouteTable, Error> {
        match self.location {
            RouteLocation::Aws { region, .. } => aws::routes::observe(self.accounts, region, self.parent, self.subnet, &self.owner).await,
            RouteLocation::Azure { subscription, resource_group, region, .. } => azure::routes::observe(self.accounts, subscription, resource_group, region, self.subnet, &self.owner).await,
            RouteLocation::Google { project, .. } => google::routes::observe(self.accounts, project, self.parent, &self.owner).await,
        }
    }

    pub async fn create_table(&self) -> Result<TableIdentity, Error> {
        match self.location {
            RouteLocation::Aws { region, .. } => aws::routes::create_table(self.accounts, region, self.parent, &self.owner).await,
            RouteLocation::Azure { subscription, resource_group, region, .. } => azure::routes::create_table(self.accounts, subscription, resource_group, region, &self.owner).await,
            RouteLocation::Google { .. } => Err(self.unavailable()),
        }
    }

    pub async fn attach_table(&self, table: &TableIdentity) -> Result<TableAttachment, Error> {
        match self.location {
            RouteLocation::Aws { region, .. } => aws::routes::attach_table(self.accounts, region, self.parent, self.subnet, &self.owner, table).await,
            RouteLocation::Azure { subscription, resource_group, region, .. } =>
                azure::routes::attach_table(self.accounts, subscription, resource_group, region, self.subnet, &self.owner, table).await,
            RouteLocation::Google { .. } => Err(self.unavailable()),
        }
    }

    pub async fn scope_instance(&self, machine: VirtualMachine<'_>, desired: Option<bool>) -> Result<bool, Error> {
        match self.location {
            RouteLocation::Google { project, .. } => google::routes::scope_instance(self.accounts, project, self.parent, self.subnet, &self.owner, machine, desired).await,
            _ => Err(self.unavailable()),
        }
    }

    pub async fn next_hop(&self, machine: VirtualMachine<'_>, gateway: &Instance, destination: IpNet) -> Result<NextHop, Error> {
        (gateway.ready && gateway.id != self.subnet).ok_or_else(|| self.unavailable())?;
        let prefix = gateway.prefixes.iter().copied().filter(|prefix| prefix.addr().is_ipv4() == destination.addr().is_ipv4()).exactly_one().map_err(|_| self.unavailable())?;
        match self.location {
            RouteLocation::Aws { region, .. } => aws::routes::next_hop(self.accounts, region, self.parent, &gateway.id, prefix, machine).await,
            RouteLocation::Azure { subscription, .. } => azure::routes::next_hop(self.accounts, subscription, self.parent, &gateway.id, prefix, machine).await,
            RouteLocation::Google { project, .. } => google::routes::next_hop(self.accounts, project, self.parent, &gateway.id, prefix, machine).await,
        }
    }

    pub async fn source_destination_check(&self, machine: VirtualMachine<'_>, change: Option<(&SourceDestinationCheck, bool)>) -> Result<Option<SourceDestinationCheck>, Error> {
        match self.location {
            RouteLocation::Aws { region, .. } => aws::routes::source_destination_check(self.accounts, region, self.parent, self.subnet, machine, change).await.map(Some),
            _ => Ok(None),
        }
    }

    pub async fn reconcile(&self, table: Option<&TableIdentity>, destination: IpNet, next_hop: Option<&NextHop>, previous: Option<&CloudRoute>, attempt: Uuid) -> Result<Option<CloudRoute>, Error> {
        match self.location {
            RouteLocation::Aws { region, .. } => aws::routes::reconcile(self.accounts, region, &self.owner, table.ok_or_else(|| self.unavailable())?, destination, next_hop, previous).await,
            RouteLocation::Azure { subscription, resource_group, .. } =>
                azure::routes::reconcile(self.accounts, subscription, resource_group, &self.owner, table.ok_or_else(|| self.unavailable())?, destination, next_hop, previous).await,
            RouteLocation::Google { project, .. } => google::routes::reconcile(self.accounts, project, self.parent, &self.owner, destination, next_hop, previous, attempt).await,
        }
    }

    fn unavailable(&self) -> Error {
        let provider = match self.location {
            RouteLocation::Aws { .. } => Provider::Aws,
            RouteLocation::Azure { .. } => Provider::Azure,
            RouteLocation::Google { .. } => Provider::Google,
        };
        Error::Configuration { provider, resource: self.owner.to_string(), reason: "the route operation is unavailable in this routing scope" }
    }
}

fn route_name(owner: &str, destination: IpNet) -> String {
    match destination {
        IpNet::V4(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
        IpNet::V6(prefix) => format!("{owner}-{:x}-{}", prefix.network().to_bits(), prefix.prefix_len()),
    }
}
