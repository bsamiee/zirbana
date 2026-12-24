use std::collections::BTreeSet;

use ipnet::IpNet;
use serde_json::Value;
use zirbana::network::{Provider, Subnet, Vpc};
use zirbana_accounts::{Observation, Operation, ProviderError, Submission};
use zirbana_provisioning::change::{Action, Key};
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_provisioning::reconciler::{Attempt, Reconciler, Repetition};
use zirbana_state::journal::OperationTarget;
use zirbana_virtual_networks::networks::{self, Lookup, NetworkSpec, Networks, SubnetSpec, prefix_name};
use zirbana_virtual_networks::routes::Routes;

use super::sent;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::errors::refused;
use crate::record::Deployed;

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

    pub(super) fn target(&self) -> OperationTarget { OperationTarget::VirtualNetwork(self.declared.name.clone()) }

    pub(super) fn existing(&self) -> Option<&'definition str> { self.declared.provider.as_ref().and_then(Provider::existing) }

    pub(super) async fn read(&self) -> Result<Option<networks::Network>, ProviderError> { self.networks.read(self.existing().map_or(Lookup::Owner(&self.owner), Lookup::Id)).await }

    pub(super) fn matches(&self, network: &networks::Network) -> bool { self.networks.matches(&self.spec, network) }

    pub(super) async fn status(&self, operation: &Operation) -> Result<zirbana_accounts::Progress, ProviderError> { self.networks.status(operation).await }

    pub(super) async fn ensure(&self, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Option<networks::Network>, DeploymentError> {
        let target = self.target();
        let (action, repetition) = acquisition(self.existing().is_some());
        let network = Reconciler::new(
            repetition,
            async |_| Ok(self.read().await?.map(observed)),
            |found, _| found.is_some_and(|found| found.ready && self.matches(&found.observed)),
            async |found, Attempt { request, .. }| match found {
                None => Ok(sent(self.networks.create(&self.spec, &self.owner, request).await?, |created| Some(created.id))),
                Some(found) => mismatched(&target, found),
            },
            async |operation| self.status(operation).await,
        );
        let found = network.ensure(run, Key { address: target.clone(), action }, Value::Null.into()).await?;
        Ok(found.map(|found| found.observed))
    }

    pub(super) fn subnet<'network>(&'network self, parent: &'network networks::Network, declared: &'network Subnet) -> ProviderSubnet<'network> {
        ProviderSubnet {
            network: self,
            spec: SubnetSpec { parent, prefix: declared.cidr, location: declared.location.as_deref() },
            existing: declared.existing.as_deref(),
            owner: prefix_name(&self.owner, declared.cidr),
        }
    }

    pub(super) fn declared_subnet(&self, prefix: IpNet) -> Option<&'definition Subnet> { self.declared.subnets.iter().find(|subnet| subnet.cidr == prefix) }
}

#[derive(Debug)]
pub(super) struct ProviderSubnet<'network> {
    network: &'network ProviderNetwork<'network>,
    spec: SubnetSpec<'network>,
    existing: Option<&'network str>,
    owner: String,
}

impl ProviderSubnet<'_> {
    pub(super) async fn read(&self) -> Result<Option<networks::Network>, ProviderError> {
        self.network.networks.read_subnet(&self.spec, self.existing.map_or(Lookup::Owner(&self.owner), Lookup::Id)).await
    }

    pub(super) async fn ensure(&self, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Option<networks::Network>, DeploymentError> {
        let networks = &self.network.networks;
        let target = OperationTarget::Subnet { network: self.network.declared.name.clone(), subnet: self.spec.prefix };
        let (action, repetition) = acquisition(self.existing.is_some() || networks.is_default_subnet(&self.spec));
        let subnet = Reconciler::new(
            repetition,
            async |_| Ok(self.read().await?.map(observed)),
            |found, _| found.is_some_and(|found| found.ready && found.observed.prefixes == BTreeSet::from([self.spec.prefix])),
            async |found, Attempt { request, .. }| match found {
                None => Ok(sent(networks.create_subnet(&self.spec, &self.owner, request).await?, |created| Some(created.id))),
                Some(found) => mismatched(&target, found),
            },
            async |operation| self.network.status(operation).await,
        );
        let found = subnet.ensure(run, Key { address: target.clone(), action }, Value::Null.into()).await?;
        Ok(found.map(|found| found.observed))
    }

    pub(super) async fn delete(&self, expected: &networks::Network, request: uuid::Uuid) -> Result<Option<Operation>, ProviderError> {
        self.network.networks.delete_subnet(&self.spec, expected, &self.owner, request).await
    }

    pub(super) async fn metadata(&self) -> Result<Option<String>, ProviderError> { self.network.networks.subnet_metadata(&self.spec, &self.owner).await }

    pub(super) async fn forget(&self, request: uuid::Uuid) -> Result<(), ProviderError> { self.network.networks.forget_subnet(&self.spec, &self.owner, request).await }

    pub(super) fn routes(&self, subnet: &networks::Network) -> Routes { Routes::of(&self.network.networks, self.spec.parent, subnet, &self.owner) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) const fn acquisition(existing: bool) -> (Action, Repetition) { if existing { (Action::Adopt, Repetition::Conditional) } else { (Action::Create, Repetition::Owner) } }

pub(super) fn observed(network: networks::Network) -> Observation<networks::Network> { Observation::new(network.id.clone(), network.identity.clone(), None, network.ready, network) }

fn mismatched(target: &OperationTarget, found: &Observation<networks::Network>) -> Result<Submission, DeploymentError> {
    (!found.ready).then_some(Submission { id: None, operation: None }).ok_or_else(|| refused(target, "has no native resource matching the declaration"))
}
