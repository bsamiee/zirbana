use std::collections::BTreeSet;

use backon::{BackoffBuilder, ExponentialBuilder};
use ipnet::{IpNet, Ipv4Net};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::network::{Provider, Subnet, Vpc};
use zirbana_accounts::{Progress, ProviderError};
use zirbana_virtual_networks::internet_access::Ingress;
use zirbana_virtual_networks::networks::{self, Lookup, NetworkSpec, Networks, SubnetSpec, prefix_name};
use zirbana_virtual_networks::routes::{Routes, digitalocean};
use zirbana_virtual_networks::{Operation, Outcome};

use super::refuse;
use crate::DeploymentError;
use crate::accounts::{AccountError, Accounts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct ProviderNetwork<'definition> {
    pub(super) networks: Networks,
    declared: &'definition Vpc,
    owner: String,
}

impl<'definition> ProviderNetwork<'definition> {
    pub(super) async fn open(accounts: &Accounts, declared: &'definition Vpc, owner: String) -> Result<Option<Self>, AccountError> {
        match &declared.provider {
            Some(provider) => Ok(Some(Self { networks: accounts.networks(provider, &owner).await?, declared, owner })),
            None => Ok(None),
        }
    }

    pub(super) const fn provider(&self) -> zirbana_accounts::Provider { self.networks.provider() }

    pub(super) fn existing(&self) -> Option<&'definition str> {
        match self.declared.provider.as_ref()? {
            Provider::Aws { existing, .. } | Provider::Azure { existing, .. } | Provider::Digitalocean { existing, .. } | Provider::Google { existing, .. } => existing.as_deref(),
        }
    }

    pub(super) fn check(&self) -> Result<(), DeploymentError> {
        if self.existing().is_none() {
            self.networks.check(&self.spec())?;
        }
        match self.declared.subnets.iter().flat_map(|subnet| &subnet.routes).find(|route| matches!((&self.networks, route.to), (Networks::Digitalocean(_), IpNet::V6(_)))) {
            Some(route) => Err(refuse(&self.declared.name, format!("the provider cannot reconcile subnet-scoped route {}", route.to))),
            None => Ok(()),
        }
    }

    pub(super) async fn read(&self) -> Result<Option<networks::Network>, ProviderError> { self.networks.read(self.existing().map_or(Lookup::Owner(&self.owner), Lookup::Id)).await }

    pub(super) async fn create(&self, request: Uuid) -> Result<Outcome<networks::Network>, ProviderError> { self.networks.create(&self.spec(), &self.owner, request).await }

    pub(super) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.networks.status(operation).await }

    pub(super) async fn enable_internet_access(&self, network: &networks::Network, tcp_ports: BTreeSet<u16>) -> Result<(), ProviderError> {
        let ingress = Ingress { sources: BTreeSet::from([Ipv4Net::default()]), tcp_ports, udp_ports: BTreeSet::new() };
        while let Some(operation) = self.networks.enable_internet_access(network, &self.spec(), &ingress, &self.owner, Uuid::new_v4()).await? {
            let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
            while self.status(&operation).await? == Progress::Pending {
                sleep(delays.next().unwrap_or_default()).await;
            }
        }
        Ok(())
    }

    pub(super) fn matches(&self, network: &networks::Network) -> bool { self.networks.matches(&self.spec(), network) }

    pub(super) fn subnet<'network>(&'network self, parent: &'network networks::Network, declared: &'network Subnet) -> ProviderSubnet<'network> {
        ProviderSubnet {
            networks: &self.networks,
            spec: SubnetSpec { parent, prefix: declared.cidr, location: declared.location.as_deref() },
            existing: declared.existing.as_deref(),
            owner: prefix_name(&self.owner, declared.cidr),
        }
    }

    fn spec(&self) -> NetworkSpec { NetworkSpec { prefixes: self.declared.blocks.iter().copied().collect(), subnets: self.declared.subnets.iter().map(|subnet| subnet.cidr).collect() } }
}

#[derive(Debug)]
pub(super) struct ProviderSubnet<'network> {
    networks: &'network Networks,
    spec: SubnetSpec<'network>,
    existing: Option<&'network str>,
    owner: String,
}

impl ProviderSubnet<'_> {
    pub(super) fn is_adopted(&self) -> bool { self.existing.is_some() || self.networks.is_default_subnet(&self.spec) }

    pub(super) async fn read(&self) -> Result<Option<networks::Network>, ProviderError> { self.networks.read_subnet(&self.spec, self.existing.map_or(Lookup::Owner(&self.owner), Lookup::Id)).await }

    pub(super) async fn create(&self, request: Uuid) -> Result<Outcome<networks::Network>, ProviderError> { self.networks.create_subnet(&self.spec, &self.owner, request).await }

    pub(super) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.networks.status(operation).await }

    pub(super) fn matches(&self, subnet: &networks::Network) -> bool { subnet.prefixes.iter().eq([&self.spec.prefix]) }

    pub(super) fn routes(&self, subnet: &networks::Network) -> Option<Routes> { Routes::of(self.networks, self.spec.parent, subnet, &self.owner) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn droplet_routes(networks: &Networks, network: &networks::Network, subnet: &networks::Network) -> Result<Option<digitalocean::Routes>, ProviderError> {
    match networks {
        Networks::Digitalocean(networks) => digitalocean::Routes::new(networks.client.clone(), &network.id, &subnet.id).map(Some),
        _ => Ok(None),
    }
}
