use backon::{BackoffBuilder, ExponentialBuilder};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana_accounts::Operation;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::networks::{Lookup, Network, Networks};

use super::provider_network::ProviderNetwork;
use super::routes::Journal;
use super::{Topology, answered, finished, provider_operation, refuse, retained};
use crate::DeploymentError;
use crate::record::Deployed;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology<'_> {
    pub(crate) async fn find(&self, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<String>, DeploymentError> {
        let network = match target {
            OperationTarget::VirtualNetwork(network) | OperationTarget::Subnet { network, .. } | OperationTarget::Nat { network, .. } => network,
            OperationTarget::Peering { .. } => return Ok(retained::<zirbana_virtual_networks::peerings::Peering>(state, target)?.and_then(|held| held.identities.into_iter().next())),
            _ => return Ok(None),
        };
        let vpc = self.provider_network(network).await?;
        let found = match target {
            OperationTarget::Nat { subnet, .. } => return Ok(self.nat(&vpc, state, network, *subnet).await?.map(|gateway| gateway.id)),
            OperationTarget::Subnet { subnet, .. } => self.subnet(&vpc, *subnet).await?.map(|(_, found)| found),
            _ => vpc.read().await?,
        };
        let recorded = retained::<Network>(state, target)?;
        let same = found.as_ref().zip(recorded.as_ref()).is_none_or(|(found, recorded)| found.identity == recorded.identity);
        same.ok_or_else(|| refuse(network, format!("{target} has a different native identity from the recorded one")))?;
        Ok(found.map(|found| found.id))
    }

    pub(crate) async fn remove(&self, target: &OperationTarget, claim: &mut Claim<'_, Deployed>, revision: Revision, deadline: Instant) -> Result<OperationId, DeploymentError> {
        let removing = async {
            match target {
                OperationTarget::Peering { network, .. } => {
                    let id = withdrawn(claim, target, revision).await?;
                    super::peering::converge(self, claim, &id, deadline, true).await?.ok_or_else(|| refuse(network, format!("{target} is still retiring")))?;
                    Ok(id)
                }
                OperationTarget::Nat { network, subnet } => {
                    let vpc = self.provider_network(network).await?;
                    self.clear_routes(&vpc, *subnet, (claim, revision), |destination| destination == IpNet::V4(Ipv4Net::default())).await?;
                    let known = self.nat(&vpc, claim.state(), network, *subnet).await?;
                    retire(claim, (&vpc.networks, revision), target, async |_| match (&known, vpc.networks.nat_gateways()) {
                        (Some(known), Some(api)) => {
                            let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
                            while let Some(found) = api.read(Lookup::Id(&known.id)).await? {
                                api.delete(&found).await?;
                                sleep(delays.next().unwrap_or_default()).await;
                            }
                            Ok(None)
                        }
                        _ => Ok(None),
                    })
                    .await
                }
                OperationTarget::Subnet { network, subnet } => {
                    let vpc = self.provider_network(network).await?;
                    self.clear_routes(&vpc, *subnet, (claim, revision), |_| true).await?;
                    self.remove_table(&vpc, *subnet, (claim, revision)).await?;
                    let found = self.subnet(&vpc, *subnet).await?;
                    let declared = declared(*subnet);
                    retire(claim, (&vpc.networks, revision), target, async |request| match &found {
                        Some((parent, found)) => Ok(vpc.subnet(parent, &declared).delete(found, request).await?),
                        None => Ok(None),
                    })
                    .await
                }
                OperationTarget::VirtualNetwork(network) => {
                    let vpc = self.provider_network(network).await?;
                    let found = vpc.read().await?.map(|found| Network { revision: None, ..found });
                    let id = retire(claim, (&vpc.networks, revision), target, async |request| match &found {
                        Some(found) => Ok(vpc.networks.delete(found, &vpc.owner, request).await?),
                        None => Ok(None),
                    });
                    let id = id.await?;
                    let access = OperationTarget::InternetAccess(network.clone());
                    if claim.state().journal().current(&access).is_some() {
                        retire(claim, (&vpc.networks, revision), &access, async |_| Ok(None)).await?;
                    }
                    Ok(id)
                }
                _ => Err(refuse(self.environment.id.name(), format!("{target} is no part of a network"))),
            }
        };
        timeout_at(deadline, Box::pin(removing)).await.map_err(|_| refuse(self.environment.id.name(), format!("{target} was not removed before the deadline")))?
    }

    async fn provider_network(&self, name: &Name) -> Result<ProviderNetwork<'_>, DeploymentError> {
        let declared: &Vpc = self.declared(name)?;
        self.open(declared).await?.ok_or_else(|| refuse(name, "its recorded declaration names no provider"))
    }

    async fn subnet(&self, vpc: &ProviderNetwork<'_>, prefix: IpNet) -> Result<Option<(Network, Network)>, DeploymentError> {
        let Some(parent) = vpc.read().await? else { return Ok(None) };
        let found = vpc.subnet(&parent, &declared(prefix)).read().await?;
        Ok(found.map(|found| (parent, Network { revision: None, ..found })))
    }

    async fn nat(&self, vpc: &ProviderNetwork<'_>, state: &Snapshot<Deployed>, network: &Name, subnet: IpNet) -> Result<Option<NatGateway>, DeploymentError> {
        let Some(api) = vpc.networks.nat_gateways() else { return Ok(None) };
        let recorded = retained::<NatGateway>(state, &OperationTarget::Nat { network: network.clone(), subnet })?;
        let name = super::nat::name(self, network, subnet);
        Ok(api.read(recorded.as_ref().map_or(Lookup::Owner(&name), |held| Lookup::Id(&held.id))).await?)
    }

    async fn clear_routes(&self, vpc: &ProviderNetwork<'_>, prefix: IpNet, (claim, revision): (&mut Claim<'_, Deployed>, Revision), selected: impl Fn(IpNet) -> bool) -> Result<(), DeploymentError> {
        let name = &vpc.declared.name;
        let recorded = claim.state().journal().iter().filter_map(|(id, _)| match &id.target {
            OperationTarget::SubnetRoute { network, subnet, destination } if network == name && *subnet == prefix && selected(*destination) =>
                claim.state().journal().current(&id.target).map(|_| *destination),
            _ => None,
        });
        let recorded = recorded.unique().collect::<Vec<_>>();
        if recorded.is_empty() {
            return Ok(());
        }
        let Some((parent, found)) = self.subnet(vpc, prefix).await? else {
            for destination in recorded {
                retire(claim, (&vpc.networks, revision), &OperationTarget::SubnetRoute { network: name.clone(), subnet: prefix, destination }, async |_| Ok(None)).await?;
            }
            return Ok(());
        };
        let routes = vpc.subnet(&parent, &declared(prefix)).routes(&found);
        for destination in recorded {
            let observed = routes.read().await?;
            let mut journal = Journal { network: name, subnet: prefix, routes: &routes, revision, claim };
            journal.retire(destination, super::routes::find(&observed, destination)?, observed.managed.as_ref()).await?;
        }
        Ok(())
    }

    async fn remove_table(&self, vpc: &ProviderNetwork<'_>, prefix: IpNet, (claim, revision): (&mut Claim<'_, Deployed>, Revision)) -> Result<(), DeploymentError> {
        let (network, subnet) = (vpc.declared.name.clone(), prefix);
        let [attachment, table] = [OperationTarget::SubnetRouteAttachment { network: network.clone(), subnet }, OperationTarget::SubnetRouteTable { network, subnet }];
        if [&attachment, &table].into_iter().all(|target| claim.state().journal().current(target).is_none()) {
            return Ok(());
        }
        let found = self.subnet(vpc, prefix).await?;
        let declared = declared(prefix);
        let routes = found.as_ref().map(|(parent, found)| vpc.subnet(parent, &declared).routes(found));
        for target in [attachment, table] {
            if claim.state().journal().current(&target).is_none() {
                continue;
            }
            let attached = matches!(target, OperationTarget::SubnetRouteAttachment { .. });
            retire(claim, (&vpc.networks, revision), &target, async |request| {
                let Some(routes) = &routes else { return Ok(None) };
                let observed = routes.read().await?;
                Ok(match (observed.managed, observed.attached) {
                    (Some(managed), Some(held)) if attached && held.table == managed.id => routes.detach_table(&held, request).await?,
                    (Some(managed), _) if !attached => routes.delete_table(&managed, request).await?,
                    _ => None,
                })
            })
            .await?;
        }
        Ok(())
    }
}

fn declared(cidr: IpNet) -> Subnet { Subnet { cidr, machines: Vec::new(), routes: Vec::new(), location: None, existing: None, nat: None } }

pub(crate) async fn withdrawn(claim: &mut Claim<'_, Deployed>, target: &OperationTarget, revision: Revision) -> Result<OperationId, DeploymentError> {
    let journal = claim.state().journal();
    if let Some((id, _)) = journal.unsettled_for(target, OperationAction::Retire) {
        return Ok(id.clone());
    }
    let unfinished = journal.unsettled().filter(|(id, _)| id.target == *target).map(|(id, _)| id.clone()).collect::<Vec<_>>();
    for id in unfinished {
        claim.finish(&id, OperationOutcome::Rejected { reason: "its declaration was removed before it finished".to_owned() }, Timestamp::now()).await?;
    }
    Ok(OperationId { revision, target: target.clone(), action: OperationAction::Retire })
}

async fn retire(
    claim: &mut Claim<'_, Deployed>,
    (networks, revision): (&Networks, Revision),
    target: &OperationTarget,
    delete: impl AsyncFn(Uuid) -> Result<Option<Operation>, DeploymentError>,
) -> Result<OperationId, DeploymentError> {
    let id = withdrawn(claim, target, revision).await?;
    let request = claim.intend(&id, Timestamp::now(), None).await?;
    let mut running = claim.state().journal().get(&id).map(provider_operation).transpose()?.flatten().map(|(_, operation)| operation);
    loop {
        if let Some(operation) = &running {
            finished(networks, operation).await?;
        }
        running = answered(claim, &id, delete(request).await).await?;
        let Some(operation) = &running else { break };
        claim.receive(&id, NativeReceipt::ProviderOperation { locator: target.to_string(), operation: serde_json::to_value(operation)? }).await?;
    }
    claim.complete(&id, NativeReceipt::Removed, Timestamp::now()).await?;
    Ok(id)
}
