use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::network::Subnet;
use zirbana_accounts::{Observation, Progress, Submission};
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_provisioning::reconciler::{Attempt, Reconciler, Repetition};
use zirbana_state::environment::Snapshot;
use zirbana_state::journal::OperationTarget;
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::networks::Network;
use zirbana_virtual_networks::routes::{NextHop, Route, Routes};

use super::nat::default_route;
use super::provider_network::{ProviderNetwork, observed};
use super::routes::{SubnetRoutes, attached, managed};
use super::{Topology, refuse, routes};
use crate::DeploymentError;
use crate::errors::refused;
use crate::record::{Deployed, history, identified, recorded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(transparent)]
struct SubnetRemoval {
    #[serde(skip)]
    parent: Network,
    #[serde(skip)]
    metadata_only: bool,
    subnet: Network,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology<'_> {
    pub(crate) async fn find(&self, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<String>, DeploymentError> {
        let network = match target {
            OperationTarget::VirtualNetwork(network) | OperationTarget::Subnet { network, .. } | OperationTarget::Nat { network, .. } => network,
            OperationTarget::Peering { .. } => return super::peering::find(self, state, target).await,
            _ => return Ok(None),
        };
        let vpc = self.provider_network(network).await?;
        let found = match target {
            OperationTarget::Nat { subnet, .. } => return Ok(super::nat::find(self, &vpc, state, *subnet).await?.map(|gateway| gateway.id)),
            OperationTarget::Subnet { subnet, .. } => match segment(&vpc, *subnet).await? {
                Some((parent, found)) => {
                    identified(&history(state, &vpc.target())?, &vpc.target(), Some(&observed(parent)))?;
                    Some(found)
                }
                None => None,
            },
            _ => vpc.read().await?,
        };
        let found = found.map(observed);
        identified(&history(state, target)?, target, found.as_ref())?;
        Ok(found.map(|found| found.identity.id))
    }

    pub(crate) async fn remove(&self, target: &OperationTarget, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Uuid, DeploymentError> {
        let nothing = || Submission { id: None, operation: None };
        match target {
            OperationTarget::Peering { .. } => super::peering::disconnect(self, run, target).await,
            OperationTarget::Nat { network, subnet } => {
                let vpc = self.provider_network(network).await?;
                if let Some(gateway) = recorded::<NatGateway>(&run.journal.state(), target)? {
                    let destination = default_route();
                    let route = recorded::<Route>(&run.journal.state(), &routes::target(network, *subnet, destination))?;
                    if route.is_some_and(|route| route.next_hop == Some(NextHop::NatGateway(gateway.id))) {
                        clear_routes(&vpc, *subnet, run, |candidate| candidate == destination).await?;
                    }
                }
                let state = run.journal.state();
                let gateway = Reconciler::new(
                    Repetition::Conditional,
                    async |_| Ok(super::nat::find(self, &vpc, &state, *subnet).await?.map(|found| Observation::new(found.id.clone(), found.id.clone(), None, found.is_active(), found))),
                    |found, _| found.is_none(),
                    async |found, _| {
                        if let Some((found, api)) = found.zip(vpc.networks.nat_gateways()) {
                            api.delete(&found.observed).await?;
                        }
                        Ok(nothing())
                    },
                    async |_| Ok(Progress::Finished),
                );
                gateway.retire(run, target.clone(), Value::Null.into()).await
            }
            OperationTarget::Subnet { network, subnet } => {
                let vpc = self.provider_network(network).await?;
                clear_routes(&vpc, *subnet, run, |_| true).await?;
                remove_table(&vpc, *subnet, run).await?;
                let fallback = undeclared(*subnet);
                let declared = vpc.declared_subnet(*subnet).unwrap_or(&fallback);
                let parent_target = vpc.target();
                let state = run.journal.state();
                let removal = Reconciler::new(
                    Repetition::Conditional,
                    async |_| {
                        let Some(parent) = vpc.read().await? else { return Ok(None) };
                        identified(&history(&state, &parent_target)?, &parent_target, Some(&observed(parent.clone())))?;
                        let child = vpc.subnet(&parent, declared);
                        let (native, metadata_only) = match child.read().await? {
                            Some(native) => (Some(native), false),
                            None => (child.metadata().await?.map(|id| Network { id: id.clone(), identity: id, revision: None, prefixes: [*subnet].into(), ready: false }), true),
                        };
                        Ok(native.map(|native| observed(native).map(|native| SubnetRemoval { parent, metadata_only, subnet: native })))
                    },
                    |found, _| found.is_none(),
                    async |found, Attempt { request, .. }| {
                        let operation = match found.map(|found| &found.observed) {
                            Some(found) if found.metadata_only => vpc.subnet(&found.parent, declared).forget(request).await.map(|()| None)?,
                            Some(found) => vpc.subnet(&found.parent, declared).delete(&found.subnet, request).await?,
                            None => None,
                        };
                        Ok(Submission { id: None, operation })
                    },
                    async |operation| vpc.status(operation).await,
                );
                Reconciler { advances: true, ..removal }.retire(run, target.clone(), Value::Null.into()).await
            }
            OperationTarget::VirtualNetwork(network) => {
                let vpc = self.provider_network(network).await?;
                let removal = Reconciler::new(
                    Repetition::Conditional,
                    async |_| Ok(vpc.read().await?.map(|found| observed(Network { revision: None, ..found }))),
                    |found, _| found.is_none(),
                    async |found, Attempt { request, .. }| match found {
                        Some(found) => Ok(Submission { id: None, operation: vpc.networks.delete(&found.observed, &vpc.owner, request).await? }),
                        None => Ok(nothing()),
                    },
                    async |operation| vpc.status(operation).await,
                );
                Reconciler { advances: true, ..removal }.retire(run, target.clone(), Value::Null.into()).await
            }
            _ => Err(refused(target, "is no part of a network")),
        }
    }

    async fn provider_network(&self, name: &Name) -> Result<ProviderNetwork<'_>, DeploymentError> {
        self.open(self.declared(name)?).await?.ok_or_else(|| refuse(name, "its recorded declaration names no provider"))
    }
}

async fn clear_routes(vpc: &ProviderNetwork<'_>, prefix: IpNet, run: &Provisioning<Shared<'_, '_, Deployed>>, selected: impl Fn(IpNet) -> bool) -> Result<(), DeploymentError> {
    let name = &vpc.declared.name;
    let state = run.journal.state();
    let journal = state.journal();
    let recorded = journal.iter().filter_map(|(id, _)| match &id.target {
        OperationTarget::SubnetRoute { network, subnet, destination } if network == name && *subnet == prefix && selected(*destination) => journal.current(&id.target).map(|_| *destination),
        _ => None,
    });
    let recorded = recorded.unique().collect::<Vec<_>>();
    let routes = routes(vpc, prefix, !recorded.is_empty()).await?;
    for destination in recorded {
        match &routes {
            Some(routes) => {
                let table = routes.read().await?.managed;
                SubnetRoutes { network: name, subnet: prefix, routes }.withdraw(run, destination, table.as_ref()).await?;
            }
            None => _ = run.forget::<_, DeploymentError>(&OperationTarget::SubnetRoute { network: name.clone(), subnet: prefix, destination }).await?,
        }
    }
    Ok(())
}

async fn remove_table(vpc: &ProviderNetwork<'_>, prefix: IpNet, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<(), DeploymentError> {
    let (network, subnet) = (vpc.declared.name.clone(), prefix);
    let [attachment, table] = [OperationTarget::SubnetRouteAttachment { network: network.clone(), subnet }, OperationTarget::SubnetRouteTable { network, subnet }];
    let held = [&attachment, &table].map(|target| run.journal.state().journal().current(target).is_some());
    let Some(routes) = routes(vpc, prefix, held.contains(&true)).await? else {
        run.forget::<_, DeploymentError>(&attachment).await?;
        return run.forget(&table).await.map(drop);
    };
    let [is_attached, is_created] = held;
    if is_attached {
        let removal = Reconciler::new(
            Repetition::Conditional,
            async |_| {
                let current = routes.read().await?;
                Ok(current.attached.filter(|native| current.managed.as_ref().is_some_and(|managed| managed.id == native.table)).map(attached))
            },
            |found, _| found.is_none(),
            async |found, Attempt { request, .. }| match found {
                Some(found) => Ok::<_, DeploymentError>(Submission { id: None, operation: routes.detach_table(&found.observed, request).await? }),
                None => Ok(Submission { id: None, operation: None }),
            },
            async |operation| routes.status(operation).await,
        );
        Reconciler { advances: true, ..removal }.retire(run, attachment, Value::Null.into()).await?;
    }
    if is_created {
        let removal = Reconciler::new(
            Repetition::Conditional,
            async |_| Ok(routes.read().await?.managed.map(managed)),
            |found, _| found.is_none(),
            async |found, Attempt { request, .. }| match found {
                Some(found) => Ok::<_, DeploymentError>(Submission { id: None, operation: routes.delete_table(&found.observed, request).await? }),
                None => Ok(Submission { id: None, operation: None }),
            },
            async |operation| routes.status(operation).await,
        );
        Reconciler { advances: true, ..removal }.retire(run, table, Value::Null.into()).await?;
    }
    Ok(())
}

async fn routes(vpc: &ProviderNetwork<'_>, prefix: IpNet, needed: bool) -> Result<Option<Routes>, DeploymentError> {
    if !needed {
        return Ok(None);
    }
    Ok(segment(vpc, prefix).await?.map(|(parent, found)| vpc.subnet(&parent, &undeclared(prefix)).routes(&found)))
}

async fn segment(vpc: &ProviderNetwork<'_>, prefix: IpNet) -> Result<Option<(Network, Network)>, DeploymentError> {
    let Some(parent) = vpc.read().await? else { return Ok(None) };
    let fallback = undeclared(prefix);
    let found = vpc.subnet(&parent, vpc.declared_subnet(prefix).unwrap_or(&fallback)).read().await?;
    Ok(found.map(|found| (parent, Network { revision: None, ..found })))
}

const fn undeclared(cidr: IpNet) -> Subnet { Subnet { cidr, machines: Vec::new(), routes: Vec::new(), location: None, existing: None, nat: None } }
