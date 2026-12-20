use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::types::{ResourceType, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode};
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use google_cloud_compute_v1::model::{Network, NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest, network_peering};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_document::network::vpc::NetworkProvider;

use super::{Instance, OperationScope, Outcome, Receipt, Scope, aws, digitalocean, google, same_identity};
use crate::account::Provider;
use crate::azure::{AzureOperation, NETWORK_API, Reference, Resource, Revision, arm};
use crate::compute::lifecycle::Completion;
use crate::error::{VendorsError, aws_error, aws_mutation, sdk};

// --- [CONNECTION] ----------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
}

impl Side {
    const BOTH: [Self; 2] = [Self::Left, Self::Right];

    const fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    fn get<T>(self, [left, right]: [T; 2]) -> T {
        match self {
            Self::Left => left,
            Self::Right => right,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeeringConnection {
    pub identities: Vec<String>,
    pub state: PeeringStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PeeringStatus {
    PendingAcceptance,
    Provisioning,
    Active,
    Retiring,
    Unknown,
}

#[derive(Debug)]
pub struct Peering<'network> {
    sides: [(&'network Scope<'network>, &'network Instance); 2],
    name: String,
    recorded: Vec<String>,
}

impl<'network> Peering<'network> {
    pub fn new(left: (&'network Scope<'network>, &'network Instance), right: (&'network Scope<'network>, &'network Instance)) -> Result<Self, VendorsError> {
        let provider = left.0.provider();
        let distinct = match (left.0.provider, right.0.provider) {
            (NetworkProvider::Aws { region: left_region, .. }, NetworkProvider::Aws { region: right_region, .. }) => left_region != right_region || left.1.id != right.1.id,
            (NetworkProvider::Google { project: left_project, .. }, NetworkProvider::Google { project: right_project, .. }) =>
                left_project != right_project || !same_identity(provider, &left.1.id, &right.1.id),
            _ => !same_identity(provider, &left.1.id, &right.1.id),
        };
        (distinct && provider == right.0.provider()).then_some(()).ok_or_else(|| left.0.refuse("a peering must connect two distinct networks on one provider"))?;
        let mut endpoints = [&left.1.id, &right.1.id];
        endpoints.sort_unstable();
        let [first, second] = endpoints;
        let attempt = Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("{provider}/{first}/{second}").as_bytes());
        Ok(Self { sides: [left, right], name: format!("peer-{}", attempt.simple()), recorded: Vec::new() })
    }

    #[must_use]
    pub fn with_recorded_identity(mut self, expected: &PeeringConnection) -> Self {
        self.recorded.clone_from(&expected.identities);
        self
    }

    #[must_use]
    pub fn matches_recorded(&self, observed: &PeeringConnection) -> bool {
        let provider = Side::Left.get(self.sides).0.provider();
        self.recorded.len() == observed.identities.len()
            && self.recorded.iter().zip(&observed.identities).all(|(expected, actual)| same_identity(provider, expected, actual))
    }

    pub async fn observe(&self) -> Result<Option<PeeringConnection>, VendorsError> {
        let [(left, source), (right, target)] = self.sides;
        match (left.provider, right.provider) {
            (NetworkProvider::Aws { region, .. }, NetworkProvider::Aws { region: remote, .. }) => {
                let clients = self.aws_clients(region, remote).await?;
                self.aws_peer(&clients).await?.map(|(peer, _)| aws_connection(&peer)).transpose()
            }
            (NetworkProvider::Azure { .. }, NetworkProvider::Azure { .. }) => {
                let (left_result, right_result) = futures::join!(self.azure_side(Side::Left), self.azure_side(Side::Right));
                let observed_left = left_result?;
                let observed_right = right_result?;
                Ok(combine(observed_left, observed_right))
            }
            (NetworkProvider::Google { .. }, NetworkProvider::Google { .. }) => {
                let (left_result, right_result) = futures::join!(self.google_side(Side::Left), self.google_side(Side::Right));
                let observed_left = left_result?;
                let observed_right = right_result?;
                Ok(combine(observed_left, observed_right))
            }
            (NetworkProvider::Digitalocean { .. }, NetworkProvider::Digitalocean { .. }) => {
                let api = digitalocean::Account::connect(&left.accounts, &self.name)?;
                let members = digitalocean_pair(source, target)?;
                self.digitalocean_peer(&api, members).await.map(|found| found.as_ref().map(digitalocean_connection))
            }
            _ => Err(left.refuse("these providers cannot establish native peering")),
        }
    }

    pub async fn connect(&self, attempt: Uuid) -> Result<Outcome<PeeringConnection>, VendorsError> {
        self.compare_networks().await?;
        let [(left, source), (right, target)] = self.sides;
        let provider = left.provider();
        match (left.provider, right.provider) {
            (NetworkProvider::Aws { region, .. }, NetworkProvider::Aws { region: remote, .. }) => self.connect_aws(region, remote, attempt).await.map(Outcome::Ready),
            (NetworkProvider::Azure { .. }, NetworkProvider::Azure { .. }) => {
                let (left_result, right_result) = futures::join!(self.azure_side(Side::Left), self.azure_side(Side::Right));
                let [left_side, right_side] = [left_result?, right_result?];
                let missing = [left_side.is_none(), right_side.is_none()];
                if let Some(existing) = combine(left_side, right_side).filter(|existing| matches!(existing.state, PeeringStatus::Active | PeeringStatus::Retiring | PeeringStatus::Unknown) || missing == [false, false]) {
                    return Ok(Outcome::Ready(existing));
                }
                for side in Side::BOTH {
                    if side.get(missing)
                        && let Some(receipt) = self.azure_apply(side, Some(target_for(self.sides, side)), attempt).await?
                    {
                        return Ok(receipt.pending(&self.name));
                    }
                }
                self.observe().await?.map(Outcome::Ready).ok_or_else(|| self.missing())
            }
            (NetworkProvider::Google { .. }, NetworkProvider::Google { .. }) => {
                let (left_result, right_result) = futures::join!(self.google_side(Side::Left), self.google_side(Side::Right));
                let [left_side, right_side] = [left_result?, right_result?];
                let missing = [left_side.is_none(), right_side.is_none()];
                if let Some(existing) = combine(left_side, right_side).filter(|existing| matches!(existing.state, PeeringStatus::Active | PeeringStatus::Retiring | PeeringStatus::Unknown) || missing == [false, false]) {
                    return Ok(Outcome::Ready(existing));
                }
                for side in Side::BOTH {
                    if side.get(missing) {
                        return self.google_apply(side, true, attempt).await.map(|receipt| receipt.pending(&self.name));
                    }
                }
                self.observe().await?.map(Outcome::Ready).ok_or_else(|| self.missing())
            }
            (NetworkProvider::Digitalocean { .. }, NetworkProvider::Digitalocean { .. }) => {
                let api = digitalocean::Account::connect(&left.accounts, &self.name)?;
                let members = digitalocean_pair(source, target)?;
                match self.digitalocean_peer(&api, members).await? {
                    Some(peering) => Ok(Outcome::Ready(digitalocean_connection(&peering))),
                    None => {
                        let name = self.name.parse().map_err(sdk(provider, "form the VPC peering name"))?;
                        api.create_peering(&name, members).await.map(|peer| Outcome::Ready(digitalocean_connection(&peer)))
                    }
                }
            }
            _ => Err(left.refuse("these providers cannot establish native peering")),
        }
    }

    pub async fn retire(&self, expected: &PeeringConnection, attempt: Uuid) -> Result<Option<Receipt>, VendorsError> {
        let Some(current) = self.observe().await? else { return Ok(None) };
        self.verify_expected(expected, &current.identities)?;
        let [(left, source), (right, target)] = self.sides;
        match (left.provider, right.provider) {
            (NetworkProvider::Aws { region, .. }, NetworkProvider::Aws { region: remote, .. }) => {
                let clients = self.aws_clients(region, remote).await?;
                let Some((peer, requester)) = self.aws_peer(&clients).await? else { return Ok(None) };
                let id = peer.vpc_peering_connection_id().ok_or_else(|| self.missing())?;
                self.verify_expected(expected, [id])?;
                if peer.status().and_then(|status| status.code()) == Some(&VpcPeeringConnectionStateReasonCode::Deleting) {
                    return Ok(None);
                }
                requester.get(clients.each_ref()).delete_vpc_peering_connection().vpc_peering_connection_id(id).send().await.map_err(aws_mutation("retire the VPC peering"))?;
                Ok(None)
            }
            (NetworkProvider::Azure { .. }, _) => {
                for side in Side::BOTH {
                    let Some(found) = self.azure_side(side).await? else { continue };
                    self.verify_expected(expected, &found.identities)?;
                    if found.state != PeeringStatus::Retiring
                        && let Some(receipt) = self.azure_apply(side, None, attempt).await?
                    {
                        return Ok(Some(receipt));
                    }
                }
                Ok(None)
            }
            (NetworkProvider::Google { .. }, _) => {
                for side in Side::BOTH {
                    let Some(found) = self.google_side(side).await? else { continue };
                    self.verify_expected(expected, &found.identities)?;
                    return self.google_apply(side, false, attempt).await.map(Some);
                }
                Ok(None)
            }
            (NetworkProvider::Digitalocean { .. }, _) => {
                let api = digitalocean::Account::connect(&left.accounts, &self.name)?;
                if let Some(peering) = self.digitalocean_peer(&api, digitalocean_pair(source, target)?).await? {
                    self.verify_expected(expected, [peering.id.to_string()])?;
                    api.retire_peering(&peering).await?;
                }
                Ok(None)
            }
            _ => Err(left.refuse("these providers cannot retire this native peering")),
        }
    }

    pub async fn status(&self, receipt: &Receipt) -> Result<Completion, VendorsError> {
        let matches = |side: &&(&Scope<'_>, &Instance)| match (receipt, side.0.provider) {
            (Receipt::Google { project, .. }, NetworkProvider::Google { project: current, .. }) => project == current,
            (Receipt::Azure(operation), NetworkProvider::Azure { subscription, resource_group, .. }) => Url::parse(&operation.to_string()).is_ok_and(|url| {
                url.path_segments().is_some_and(|mut segments| {
                    matches!((segments.next(), segments.next()), (Some(kind), Some(actual)) if kind.eq_ignore_ascii_case("subscriptions") && actual.eq_ignore_ascii_case(subscription))
                        && match (segments.next(), segments.next()) {
                            (Some(kind), Some(actual)) if kind.eq_ignore_ascii_case("resourceGroups") => actual.eq_ignore_ascii_case(resource_group),
                            _ => true,
                        }
                })
            }),
            _ => false,
        };
        let (scope, _) = self.sides.iter().find(matches).ok_or_else(|| self.missing())?;
        receipt.status(&scope.accounts, scope.provider(), &self.name).await
    }

    async fn compare_networks(&self) -> Result<(), VendorsError> {
        futures::future::join_all(self.sides.into_iter().map(async |(scope, expected)| {
            let observed = scope.observe().await?;
            observed
                .as_ref()
                .is_some_and(|current| same_identity(scope.provider(), &current.id, &expected.id) && current.identity == expected.identity && current.prefixes == expected.prefixes && current.ready)
                .then_some(())
                .ok_or_else(|| scope.refuse("the peer topology changed or is still being provisioned"))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map(|_| ())
    }

    fn verify_expected(&self, expected: &PeeringConnection, identities: impl IntoIterator<Item = impl AsRef<str>>) -> Result<(), VendorsError> {
        let left = Side::Left.get(self.sides).0;
        let provider = left.provider();
        identities
            .into_iter()
            .all(|id| expected.identities.iter().any(|expected| same_identity(provider, expected, id.as_ref())))
            .then_some(())
            .ok_or_else(|| left.refuse("the peering belongs to a different native connection"))
    }

    fn missing(&self) -> VendorsError { VendorsError::Incomplete { provider: Side::Left.get(self.sides).0.provider(), resource: self.name.clone() } }

    async fn aws_clients(&self, first: &str, second: &str) -> Result<[Client; 2], VendorsError> {
        let [(left, _), (right, _)] = self.sides;
        let (left_result, right_result) = futures::join!(Box::pin(left.accounts.aws(first, &self.name)), Box::pin(right.accounts.aws(second, &self.name)));
        let first_config = left_result?;
        let second_config = right_result?;
        Ok([Client::new(&first_config), Client::new(&second_config)])
    }

    async fn aws_peer(&self, clients: &[Client; 2]) -> Result<Option<(VpcPeeringConnection, Side)>, VendorsError> {
        let request = async |side: Side| {
            let (source_scope, source) = side.get(self.sides);
            let (target_scope, target) = side.other().get(self.sides);
            let (NetworkProvider::Aws { region: source_region, .. }, NetworkProvider::Aws { region: target_region, .. }) = (source_scope.provider, target_scope.provider) else {
                return Err(self.missing());
            };
            let peers: Vec<VpcPeeringConnection> = side
                .get(clients.each_ref())
                .describe_vpc_peering_connections()
                .filters(aws::filter("requester-vpc-info.vpc-id", &source.id))
                .filters(aws::filter("accepter-vpc-info.vpc-id", &target.id))
                .into_paginator()
                .items()
                .send()
                .try_collect()
                .await
                .map_err(aws_error("read VPC peerings"))?;
            Ok::<_, VendorsError>(
                peers
                    .into_iter()
                    .filter(|peer| {
                        let active = !matches!(
                            peer.status().and_then(|status| status.code()),
                            Some(
                                VpcPeeringConnectionStateReasonCode::Deleted
                                    | VpcPeeringConnectionStateReasonCode::Rejected
                                    | VpcPeeringConnectionStateReasonCode::Expired
                                    | VpcPeeringConnectionStateReasonCode::Failed
                            )
                        );
                        let region_matches = |info: Option<&aws_sdk_ec2::types::VpcPeeringConnectionVpcInfo>, expected: &str| {
                            info.and_then(|vpc| vpc.region()).is_none_or(|actual| actual == expected)
                        };
                        active && region_matches(peer.requester_vpc_info(), source_region) && region_matches(peer.accepter_vpc_info(), target_region)
                    })
                    .map(move |peer| (peer, side)),
            )
        };
        let (forward_result, reverse_result) = futures::join!(request(Side::Left), request(Side::Right));
        let forward = forward_result?;
        let reverse = reverse_result?;
        forward
            .chain(reverse)
            .at_most_one()
            .map_err(|_| VendorsError::Ambiguous { provider: Provider::Aws, resource: self.name.clone() })?
            .map(|(peer, requester)| {
                let recorded = peer.vpc_peering_connection_id().is_some_and(|id| self.recorded.iter().any(|expected| expected == id));
                (recorded || aws::owned(peer.tags(), &self.name)).then_some((peer, requester)).ok_or_else(|| Side::Left.get(self.sides).0.refuse("the connection between these VPCs has another owner"))
            })
            .transpose()
    }

    async fn connect_aws(&self, region: &str, remote: &str, attempt: Uuid) -> Result<PeeringConnection, VendorsError> {
        let [(_, source), (right, target)] = self.sides;
        let clients = self.aws_clients(region, remote).await?;
        let result = match self.aws_peer(&clients).await? {
            Some((peer, requester)) => {
                let current = aws_connection(&peer)?;
                if current.state != PeeringStatus::PendingAcceptance {
                    return Ok(current);
                }
                let id = current.identities.first().ok_or_else(|| self.missing())?;
                requester
                    .other()
                    .get(clients.each_ref())
                    .accept_vpc_peering_connection()
                    .vpc_peering_connection_id(id)
                    .send()
                    .await
                    .map_err(aws_mutation("accept the VPC peering"))?
                    .vpc_peering_connection
            }
            None => {
                let recipient = right.accounts.aws(remote, &self.name).await?;
                let owner = aws_sdk_sts::Client::new(&recipient).get_caller_identity().send().await.map_err(aws_error("identify the peer account"))?;
                Side::Left
                    .get(clients.each_ref())
                    .create_vpc_peering_connection()
                    .vpc_id(&source.id)
                    .peer_vpc_id(&target.id)
                    .peer_region(remote)
                    .peer_owner_id(owner.account.ok_or_else(|| self.missing())?)
                    .tag_specifications(aws::ownership(&self.name, ResourceType::VpcPeeringConnection, attempt))
                    .customize()
                    .config_override(Builder::new().retry_config(RetryConfig::disabled()))
                    .send()
                    .await
                    .map_err(aws_mutation("request the VPC peering"))?
                    .vpc_peering_connection
            }
        };
        aws_connection(&result.ok_or_else(|| self.missing().unconfirmed())?).map_err(VendorsError::unconfirmed)
    }

    fn azure_url(&self, side: Side) -> Result<Url, VendorsError> {
        let (scope, current) = side.get(self.sides);
        let NetworkProvider::Azure { subscription, .. } = scope.provider else { return Err(self.missing()) };
        let mut url = arm(subscription, &current.id, "Microsoft.Network", "virtualNetworks", NETWORK_API)?;
        url.path_segments_mut().map_err(|()| self.missing())?.extend(["virtualNetworkPeerings", self.name.as_str()]);
        Ok(url)
    }

    async fn azure_side(&self, side: Side) -> Result<Option<PeeringConnection>, VendorsError> {
        let url = self.azure_url(side)?;
        let manager = side.get(self.sides).0.accounts.azure(&self.name).await?;
        manager
            .find::<Resource<AzurePeer>>(&url)
            .await?
            .map(|found| {
                let id = found.id.filter(|id| id.eq_ignore_ascii_case(url.path())).ok_or_else(|| self.missing())?;
                let status = found.properties.ok_or_else(|| self.missing())?;
                status
                    .remote_virtual_network
                    .and_then(|network| network.id)
                    .is_some_and(|remote| remote.eq_ignore_ascii_case(target_for(self.sides, side)))
                    .then_some(())
                    .ok_or_else(|| side.get(self.sides).0.refuse("the peering points to another remote network"))?;
                let state = match (status.peering_state.as_deref(), status.provisioning_state.as_ref()) {
                    (_, Some(PollerStatus::UnknownValue(state))) if state.eq_ignore_ascii_case("Deleting") => PeeringStatus::Retiring,
                    (Some("Connected"), Some(PollerStatus::Succeeded)) => PeeringStatus::Active,
                    (_, Some(PollerStatus::UnknownValue(state)))
                        if ["accepted", "creating", "updating", "running"].iter().any(|pending| state.eq_ignore_ascii_case(pending)) =>
                        PeeringStatus::Provisioning,
                    (_, Some(PollerStatus::InProgress)) | (Some("Initiated"), Some(PollerStatus::Succeeded)) => PeeringStatus::Provisioning,
                    _ => PeeringStatus::Unknown,
                };
                Ok(PeeringConnection { identities: vec![id], state })
            })
            .transpose()
    }

    async fn azure_apply(&self, side: Side, target: Option<&str>, attempt: Uuid) -> Result<Option<Receipt>, VendorsError> {
        let url = self.azure_url(side)?;
        let manager = side.get(self.sides).0.accounts.azure(&self.name).await?;
        let body = target.map(|id| json!({ "properties": { "remoteVirtualNetwork": { "id": id }, "allowVirtualNetworkAccess": true } }));
        let etag = match target {
            Some(_) => None,
            None => {
                let Some(row) = manager.find::<Resource<AzurePeer>>(&url).await? else { return Ok(None) };
                row.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(url.path())).then_some(()).ok_or_else(|| self.missing())?;
                row.properties
                    .as_ref()
                    .and_then(|peer| peer.remote_virtual_network.as_ref())
                    .and_then(|network| network.id.as_deref())
                    .is_some_and(|remote| remote.eq_ignore_ascii_case(target_for(self.sides, side)))
                    .then_some(())
                    .ok_or_else(|| side.get(self.sides).0.refuse("the peering points to another remote network"))?;
                Some(row.etag.ok_or_else(|| self.missing())?)
            }
        };
        let compare = match etag.as_deref() {
            Some(etag) => Some(Revision::Match(etag)),
            None => Some(Revision::New),
        };
        let attempt = Uuid::new_v5(&attempt, url.path().as_bytes());
        let answer = manager.mutate("change the virtual network peering", body.as_ref().map_or(Method::Delete, |_| Method::Put), &url, compare, Some(attempt), body.as_ref()).await?;
        AzureOperation::from_response(&url, &answer).map(|operation| operation.map(Receipt::Azure)).map_err(VendorsError::unconfirmed)
    }

    async fn google_side(&self, side: Side) -> Result<Option<PeeringConnection>, VendorsError> {
        let (scope, network) = side.get(self.sides);
        let NetworkProvider::Google { project, .. } = scope.provider else { return Err(self.missing()) };
        let client = scope.accounts.google(&self.name).await?.networks().await?;
        let name = network.id.rsplit('/').next().filter(|name| !name.is_empty()).ok_or_else(|| self.missing())?;
        let found: Network = client.get().set_project(project).set_network(name).send().await.map_err(sdk(Provider::Google, "read VPC peering settings"))?;
        found
            .peerings
            .into_iter()
            .find(|peer| peer.name.as_deref() == Some(&self.name))
            .map(|peer| {
                let target = google::path(target_for(self.sides, side));
                peer.network.as_deref().is_some_and(|remote| google::path(remote) == target).then_some(()).ok_or_else(|| scope.refuse("the peering points to another remote network"))?;
                let state = match peer.state {
                    Some(network_peering::State::Active) => PeeringStatus::Active,
                    Some(network_peering::State::Inactive) => PeeringStatus::Provisioning,
                    _ => PeeringStatus::Unknown,
                };
                Ok(PeeringConnection { identities: vec![format!("{}/{}", network.id, self.name)], state })
            })
            .transpose()
    }

    async fn google_apply(&self, side: Side, create: bool, attempt: Uuid) -> Result<Receipt, VendorsError> {
        let (scope, network) = side.get(self.sides);
        let NetworkProvider::Google { project, .. } = scope.provider else { return Err(self.missing()) };
        let client = scope.accounts.google(&self.name).await?.networks().await?;
        let name = network.id.rsplit('/').next().filter(|name| !name.is_empty()).ok_or_else(|| self.missing())?;
        let attempt = Uuid::new_v5(&attempt, network.id.as_bytes());
        let operation = if create {
            let peer = NetworkPeering::new().set_name(&self.name).set_network(target_for(self.sides, side)).set_exchange_subnet_routes(true);
            client
                .add_peering()
                .set_project(project)
                .set_network(name)
                .set_request_id(attempt.to_string())
                .with_idempotency(true)
                .set_body(NetworksAddPeeringRequest::new().set_network_peering(peer))
                .send()
                .await
        } else {
            client
                .remove_peering()
                .set_project(project)
                .set_network(name)
                .set_request_id(attempt.to_string())
                .with_idempotency(true)
                .set_body(NetworksRemovePeeringRequest::new().set_name(&self.name))
                .send()
                .await
        }
        .map_err(sdk(Provider::Google, "change the VPC peering"))
        .map_err(VendorsError::mutation)?;
        google::submitted(project, OperationScope::Global, &self.name, attempt, operation).map(|(_, receipt)| receipt)
    }

    async fn digitalocean_peer(&self, account: &digitalocean::Account, members: [Uuid; 2]) -> Result<Option<digitalocean::Peering>, VendorsError> {
        account
            .peerings()
            .await?
            .into_iter()
            .filter(|peer| peer.members == members)
            .at_most_one()
            .map_err(|_| VendorsError::Ambiguous { provider: Provider::Digitalocean, resource: self.name.clone() })?
            .map(|peer| {
                (peer.name == self.name || self.recorded.iter().any(|id| id == &peer.id.to_string()))
                    .then_some(peer)
                    .ok_or_else(|| Side::Left.get(self.sides).0.refuse("the connection between these VPCs has another owner"))
            })
            .transpose()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AzurePeer {
    remote_virtual_network: Option<Reference>,
    peering_state: Option<String>,
    provisioning_state: Option<PollerStatus>,
}


fn target_for<'network>(sides: [(&'network Scope<'network>, &'network Instance); 2], side: Side) -> &'network str { &side.other().get(sides).1.id }

fn combine(left: Option<PeeringConnection>, right: Option<PeeringConnection>) -> Option<PeeringConnection> {
    let state = match (left.as_ref().map(|item| item.state), right.as_ref().map(|item| item.state)) {
        (None, None) => return None,
        (Some(PeeringStatus::Active), Some(PeeringStatus::Active)) => PeeringStatus::Active,
        (_, Some(PeeringStatus::Unknown)) | (Some(PeeringStatus::Unknown), _) => PeeringStatus::Unknown,
        (_, Some(PeeringStatus::Retiring)) | (Some(PeeringStatus::Retiring), _) => PeeringStatus::Retiring,
        _ => PeeringStatus::Provisioning,
    };
    let identities = left.into_iter().chain(right).flat_map(|item| item.identities).collect();
    Some(PeeringConnection { identities, state })
}

fn aws_connection(peer: &VpcPeeringConnection) -> Result<PeeringConnection, VendorsError> {
    let id = peer.vpc_peering_connection_id().ok_or_else(|| sdk(Provider::Aws, "read the VPC peering ID")("the response omitted a connection ID"))?.to_owned();
    let state = match peer.status().and_then(|status| status.code()) {
        Some(VpcPeeringConnectionStateReasonCode::Active) => PeeringStatus::Active,
        Some(VpcPeeringConnectionStateReasonCode::PendingAcceptance) => PeeringStatus::PendingAcceptance,
        Some(VpcPeeringConnectionStateReasonCode::Provisioning | VpcPeeringConnectionStateReasonCode::InitiatingRequest) => PeeringStatus::Provisioning,
        Some(VpcPeeringConnectionStateReasonCode::Deleting) => PeeringStatus::Retiring,
        _ => PeeringStatus::Unknown,
    };
    Ok(PeeringConnection { identities: vec![id], state })
}

fn digitalocean_pair(left: &Instance, right: &Instance) -> Result<[Uuid; 2], VendorsError> {
    let parse = |network: &Instance| network.id.parse().map_err(sdk(Provider::Digitalocean, "decode the VPC peering member ID"));
    let mut members = [parse(left)?, parse(right)?];
    members.sort_unstable();
    Ok(members)
}

fn digitalocean_connection(peer: &digitalocean::Peering) -> PeeringConnection {
    use digitalocean::PeeringState;

    let state = match peer.state {
        PeeringState::Active => PeeringStatus::Active,
        PeeringState::Provisioning => PeeringStatus::Provisioning,
        PeeringState::Deleting => PeeringStatus::Retiring,
        PeeringState::Unknown => PeeringStatus::Unknown,
    };
    PeeringConnection { identities: vec![peer.id.to_string()], state }
}
