use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::names::Name;
use zirbana::network::Subnet;
use zirbana_accounts::Progress;
use zirbana_compute::Identity;
use zirbana_state::environment::Snapshot;
use zirbana_state::journal::{OperationId, OperationTarget};
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::networks::Network;
use zirbana_virtual_networks::routes::{NextHop, Route, Routes};

use super::nat::default_route;
use super::provider_network::ProviderNetwork;
use super::routes::SubnetRoutes;
use super::{Topology, refuse, routes};
use crate::DeploymentError;
use crate::provisioning::{Provisioning, Resource, Steps, allocation, recorded, refused, submission};
use crate::record::Deployed;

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

impl Resource for SubnetRemoval {
    fn identity(&self) -> Identity { self.subnet.identity() }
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
                    let parent_target = vpc.target();
                    allocation(state, &parent_target)?.map_or(Ok(()), |held| held.check(&parent_target, Some(&parent)))?;
                    Some(found)
                }
                None => None,
            },
            _ => vpc.read().await?,
        };
        allocation(state, target)?.map_or(Ok(()), |held| held.check(target, found.as_ref()))?;
        Ok(found.map(|found| found.id))
    }

    pub(crate) async fn remove(&self, target: &OperationTarget, run: &mut Provisioning<'_, '_>) -> Result<OperationId, DeploymentError> {
        match target {
            OperationTarget::Peering { .. } => super::peering::disconnect(self, run, target).await,
            OperationTarget::Nat { network, subnet } => {
                let vpc = self.provider_network(network).await?;
                if let Some(gateway) = recorded::<NatGateway>(run.state(), target)? {
                    let destination = default_route();
                    let route = recorded::<Route>(run.state(), &routes::target(network, *subnet, destination))?;
                    if route.is_some_and(|route| route.next_hop == Some(NextHop::NatGateway(gateway.id))) {
                        clear_routes(&vpc, *subnet, run, |candidate| candidate == destination).await?;
                    }
                }
                let state = run.state().clone();
                let steps = Steps::of(
                    async |_| super::nat::find(self, &vpc, &state, *subnet).await,
                    |found, _| found.is_none(),
                    async |found, _| {
                        if let Some((found, api)) = found.zip(vpc.networks.nat_gateways()) {
                            api.delete(found).await?;
                        }
                        Ok(submission(None, None))
                    },
                    async |_| Ok(Progress::Finished),
                );
                run.retire(target, steps).await
            }
            OperationTarget::Subnet { network, subnet } => {
                let vpc = self.provider_network(network).await?;
                clear_routes(&vpc, *subnet, run, |_| true).await?;
                remove_table(&vpc, *subnet, run).await?;
                let fallback = undeclared(*subnet);
                let declared = vpc.declared_subnet(*subnet).unwrap_or(&fallback);
                let parent_target = vpc.target();
                let ownership = allocation(run.state(), &parent_target)?;
                let steps = Steps::of(
                    async |_| {
                        let Some(parent) = vpc.read().await? else { return Ok(None) };
                        ownership.as_ref().map_or(Ok(()), |held| held.check(&parent_target, Some(&parent)))?;
                        let child = vpc.subnet(&parent, declared);
                        Ok(match child.read().await? {
                            Some(native) => Some(SubnetRemoval { parent, metadata_only: false, subnet: native }),
                            None => child.metadata().await?.map(|id| {
                                let native = Network { id: id.clone(), identity: id, revision: None, prefixes: [*subnet].into(), ready: false };
                                SubnetRemoval { parent, metadata_only: true, subnet: native }
                            }),
                        })
                    },
                    |found, _| found.is_none(),
                    async |found, request| {
                        let operation = match found {
                            Some(found) if found.metadata_only => vpc.subnet(&found.parent, declared).forget(request).await.map(|()| None)?,
                            Some(found) => vpc.subnet(&found.parent, declared).delete(&found.subnet, request).await?,
                            None => None,
                        };
                        Ok(submission(None, operation))
                    },
                    async |operation| vpc.status(operation).await,
                );
                run.retire(target, Steps { repeats: true, ..steps }).await
            }
            OperationTarget::VirtualNetwork(network) => {
                let vpc = self.provider_network(network).await?;
                let steps = Steps::of(
                    async |_| Ok(vpc.read().await?.map(|found| Network { revision: None, ..found })),
                    |found, _| found.is_none(),
                    async |found, request| match found {
                        Some(found) => Ok(submission(None, vpc.networks.delete(found, &vpc.owner, request).await?)),
                        None => Ok(submission(None, None)),
                    },
                    async |operation| vpc.status(operation).await,
                );
                let id = run.retire(target, Steps { repeats: true, ..steps }).await?;
                run.forget(&OperationTarget::InternetAccess(network.clone())).await?;
                Ok(id)
            }
            _ => Err(refused(target, "is no part of a network")),
        }
    }

    async fn provider_network(&self, name: &Name) -> Result<ProviderNetwork<'_>, DeploymentError> {
        self.open(self.declared(name)?).await?.ok_or_else(|| refuse(name, "its recorded declaration names no provider"))
    }
}

async fn clear_routes(vpc: &ProviderNetwork<'_>, prefix: IpNet, run: &mut Provisioning<'_, '_>, selected: impl Fn(IpNet) -> bool) -> Result<(), DeploymentError> {
    let name = &vpc.declared.name;
    let journal = run.state().journal();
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
            None => run.forget(&OperationTarget::SubnetRoute { network: name.clone(), subnet: prefix, destination }).await?,
        }
    }
    Ok(())
}

async fn remove_table(vpc: &ProviderNetwork<'_>, prefix: IpNet, run: &mut Provisioning<'_, '_>) -> Result<(), DeploymentError> {
    let (network, subnet) = (vpc.declared.name.clone(), prefix);
    let [attachment, table] = [OperationTarget::SubnetRouteAttachment { network: network.clone(), subnet }, OperationTarget::SubnetRouteTable { network, subnet }];
    let held = [&attachment, &table].map(|target| run.state().journal().current(target).is_some());
    let Some(routes) = routes(vpc, prefix, held.contains(&true)).await? else {
        run.forget(&attachment).await?;
        return run.forget(&table).await;
    };
    let [is_attached, is_created] = held;
    if is_attached {
        let steps = Steps::of(
            async |_| {
                let observed = routes.read().await?;
                Ok(observed.attached.filter(|attached| observed.managed.as_ref().is_some_and(|managed| managed.id == attached.table)))
            },
            |found, _| found.is_none(),
            async |found, request| match found {
                Some(found) => Ok(submission(None, routes.detach_table(found, request).await?)),
                None => Ok(submission(None, None)),
            },
            async |operation| routes.status(operation).await,
        );
        run.retire(&attachment, Steps { repeats: true, ..steps }).await?;
    }
    if is_created {
        let steps = Steps::of(
            async |_| Ok(routes.read().await?.managed),
            |found, _| found.is_none(),
            async |found, request| match found {
                Some(found) => Ok(submission(None, routes.delete_table(found, request).await?)),
                None => Ok(submission(None, None)),
            },
            async |operation| routes.status(operation).await,
        );
        run.retire(&table, Steps { repeats: true, ..steps }).await?;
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
