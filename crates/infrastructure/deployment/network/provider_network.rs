use ipnet::IpNet;
use uuid::Uuid;
use zirbana::network::{Provider, Subnet, Vpc};
use zirbana_accounts::{Operation, ProviderError};
use zirbana_virtual_networks::Outcome;
use zirbana_virtual_networks::networks::{self, Lookup, NetworkSpec, Networks, SubnetSpec, prefix_name};
use zirbana_virtual_networks::routes::Routes;

use crate::DeploymentError;
use crate::accounts::Accounts;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct ProviderNetwork<'definition> {
    pub(super) networks: Networks,
    pub(super) declared: &'definition Vpc,
    pub(super) owner: String,
    pub(super) spec: NetworkSpec,
}

impl<'definition> ProviderNetwork<'definition> {
    pub(super) async fn open(accounts: &Accounts, declared: &'definition Vpc, owner: String) -> Result<Option<Self>, DeploymentError> {
        let Some(provider) = &declared.provider else { return Ok(None) };
        let spec = NetworkSpec { prefixes: declared.blocks.iter().copied().collect(), subnets: declared.subnets.iter().map(|subnet| subnet.cidr).collect() };
        let networks = accounts.networks(provider, &owner).await?;
        if provider.existing().is_none() {
            networks.check(&spec)?;
        }
        Ok(Some(Self { networks, declared, owner, spec }))
    }

    pub(super) fn existing(&self) -> Option<&'definition str> { self.declared.provider.as_ref().and_then(Provider::existing) }

    pub(super) async fn read(&self) -> Result<Option<networks::Network>, ProviderError> { self.networks.read(self.existing().map_or(Lookup::Owner(&self.owner), Lookup::Id)).await }

    pub(super) async fn create(&self, request: Uuid) -> Result<Outcome<networks::Network>, ProviderError> { self.networks.create(&self.spec, &self.owner, request).await }

    pub(super) fn matches(&self, network: &networks::Network) -> bool { self.networks.matches(&self.spec, network) }

    pub(super) fn subnet<'network>(&'network self, parent: &'network networks::Network, declared: &'network Subnet) -> ProviderSubnet<'network> {
        ProviderSubnet {
            networks: &self.networks,
            spec: SubnetSpec { parent, prefix: declared.cidr, location: declared.location.as_deref() },
            existing: declared.existing.as_deref(),
            owner: prefix_name(&self.owner, declared.cidr),
        }
    }

    pub(super) fn declared_subnet(&self, prefix: IpNet) -> Option<&'definition Subnet> { self.declared.subnets.iter().find(|subnet| subnet.cidr == prefix) }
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

    pub(super) async fn delete(&self, expected: &networks::Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.networks.delete_subnet(&self.spec, expected, &self.owner, request).await
    }

    pub(super) fn matches(&self, subnet: &networks::Network) -> bool { subnet.prefixes.iter().eq([&self.spec.prefix]) }

    pub(super) fn routes(&self, subnet: &networks::Network) -> Routes { Routes::of(self.networks, self.spec.parent, subnet, &self.owner) }
}
