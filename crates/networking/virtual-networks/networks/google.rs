use core::any::Any;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::subnetwork::State;
use google_cloud_compute_v1::model::{self, Subnetwork};
use google_cloud_gax::error::Error;
use google_cloud_gax::options::RequestOptionsBuilder;
use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location, resource_path, submitted};
use zirbana_accounts::google::{Client, optional, write_error};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{Lookup, Network, NetworkProvider, NetworkSpec, SubnetSpec};
use crate::internet_access::{IngressRule, InternetAccess};
use crate::outcome::Outcome;
use crate::peerings::{Pair, PeeringProvider};
use crate::routes::RouteProvider;
use crate::routes::google::SubnetRoutes;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    pub client: Client,
    pub project: String,
}

#[async_trait(?Send)]
impl NetworkProvider for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    fn repeats_creation(&self) -> bool { true }

    fn matches(&self, _: &NetworkSpec, network: &Network) -> bool { network.prefixes.is_empty() }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let is_ipv4 = spec.subnets.iter().all(|range| range.addr().is_ipv4());
        is_ipv4.ok_or_else(|| refused("a VPC", "a subnetwork needs an IPv4 range"))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }

    // --- [NETWORKS]

    async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let answer = self.vpcs().await?.get().set_project(&self.project).set_network(self.name(subject, "global/networks")?).send().await;
        let Some(found) = optional(answer, "read the VPC")? else { return Ok(None) };
        check_owner(lookup, found.description.as_deref())?;
        (found.auto_create_subnetworks == Some(false)).ok_or_else(|| refused(subject, "the network creates its own subnets"))?;
        network(subject, found.self_link, found.id, found.internal_ipv_6_range, true).map(Some)
    }

    async fn create(&self, _: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let body = model::Network::new().set_name(owner).set_description(format!("{owner}\n{request}")).set_auto_create_subnetworks(false);
        let answer = self.vpcs().await?.insert().set_project(&self.project).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await;
        Ok(Outcome::Pending { resource: owner.to_owned(), operation: self.submitted(&Location::Global, answer, "create the VPC")? })
    }

    async fn delete(&self, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = self.vpcs().await?.delete().set_project(&self.project).set_network(self.name(&network.id, "global/networks")?);
        let answer = call.set_request_id(request.to_string()).with_idempotency(true).send().await;
        self.submitted(&Location::Global, answer, "delete the VPC").map(Some)
    }

    // --- [SUBNETS]

    async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let region = location(spec)?;
        let name = self.name(subject, &format!("regions/{region}/subnetworks"))?;
        let answer = self.subnetworks().await?.get().set_project(&self.project).set_region(region).set_subnetwork(name).send().await;
        let Some(found) = optional(answer, "read the subnetwork")? else { return Ok(None) };
        check_owner(lookup, found.description.as_deref())?;
        found.network.as_deref().is_some_and(|link| resource_path(link) == spec.parent.id).ok_or_else(|| refused(subject, "the subnetwork belongs to another VPC"))?;
        let ready = found.state.as_ref().is_none_or(|state| *state == State::Ready);
        let secondary = found.secondary_ip_ranges.into_iter().filter_map(|range| range.ip_cidr_range);
        let prefixes = [found.ip_cidr_range, found.internal_ipv_6_prefix, found.external_ipv_6_prefix].into_iter().flatten().chain(secondary);
        network(subject, found.self_link, found.id, prefixes, ready).map(Some)
    }

    async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let region = location(spec)?;
        matches!(spec.prefix, IpNet::V4(_)).ok_or_else(|| refused(owner, "a subnetwork needs an IPv4 range"))?;
        let body = Subnetwork::new().set_name(owner).set_description(format!("{owner}\n{request}")).set_network(&spec.parent.id).set_ip_cidr_range(spec.prefix.to_string());
        let call = self.subnetworks().await?.insert().set_project(&self.project).set_region(region).set_body(body);
        let answer = call.set_request_id(request.to_string()).with_idempotency(true).send().await;
        Ok(Outcome::Pending { resource: owner.to_owned(), operation: self.submitted(&Location::Region(region.to_owned()), answer, "create the subnetwork")? })
    }

    async fn delete_subnet(&self, spec: &SubnetSpec<'_>, subnet: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let region = location(spec)?;
        let name = self.name(&subnet.id, &format!("regions/{region}/subnetworks"))?;
        let call = self.subnetworks().await?.delete().set_project(&self.project).set_region(region).set_subnetwork(name);
        let answer = call.set_request_id(request.to_string()).with_idempotency(true).send().await;
        self.submitted(&Location::Region(region.to_owned()), answer, "delete the subnetwork").map(Some)
    }

    // --- [CAPABILITIES]

    async fn internet_access(&self, network: &Network, spec: &NetworkSpec, owner: &str) -> Result<Option<InternetAccess>, ProviderError> {
        self.read_internet_access(network, spec, owner).await.map(Some)
    }

    async fn open(&self, network: &Network, spec: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.admit(network, spec, ingress, owner, request).await
    }

    async fn close(&self, network: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.remove_firewall_rule(network, owner, request).await }

    fn routes(&self, network: &Network, subnet: &Network, owner: &str) -> Arc<dyn RouteProvider> {
        Arc::new(SubnetRoutes { networks: self.clone(), network: network.id.clone(), subnet: subnet.id.clone(), owner: owner.to_owned(), tag: format!("n-{}", subnet.identity) })
    }

    fn peering(&self, name: &str, local: &Network, (remote, network): (&dyn Any, &Network)) -> Option<Arc<dyn PeeringProvider>> {
        let sides = [(self.clone(), local.clone()), (remote.downcast_ref::<Self>()?.clone(), network.clone())];
        Some(Arc::new(Pair { sides, name: name.to_owned() }))
    }
}

impl Networks {
    pub(crate) async fn vpcs(&self) -> Result<client::Networks, ProviderError> { self.client.open(async |credentials| client::Networks::builder().with_credentials(credentials).build().await).await }

    async fn subnetworks(&self) -> Result<client::Subnetworks, ProviderError> { self.client.open(async |credentials| client::Subnetworks::builder().with_credentials(credentials).build().await).await }

    pub(crate) fn submitted(&self, location: &Location, answer: Result<model::Operation, Error>, action: &'static str) -> Result<Operation, ProviderError> {
        answer.map_err(write_error(action)).and_then(|answer| submitted(&self.project, location, answer))
    }

    pub(crate) fn name<'id>(&self, id: &'id str, collection: &str) -> Result<&'id str, ProviderError> {
        match resource_path(id).rsplit_once('/') {
            None => Ok(id),
            Some((parent, name)) => (parent == format!("projects/{}/{collection}", self.project)).then_some(name).ok_or_else(|| refused(id, "the resource belongs to another project or region")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn location<'network>(spec: &SubnetSpec<'network>) -> Result<&'network str, ProviderError> { spec.location.ok_or_else(|| refused(&spec.prefix.to_string(), "a subnetwork needs a region")) }

fn network(subject: &str, link: Option<String>, identity: Option<u64>, prefixes: impl IntoIterator<Item = String>, ready: bool) -> Result<Network, ProviderError> {
    let (link, identity) = link.zip(identity).ok_or_else(|| missing(subject))?;
    let prefixes = prefixes.into_iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode prefixes"))?;
    Ok(Network { id: resource_path(&link).to_owned(), identity: identity.to_string(), revision: None, prefixes, ready })
}

fn check_owner(lookup: Lookup<'_>, description: Option<&str>) -> Result<(), ProviderError> {
    let is_foreign = matches!(lookup, Lookup::Owner(owner) if description.and_then(|text| text.lines().next()) != Some(owner));
    (!is_foreign).ok_or_else(|| refused(lookup.subject(), "the resource with the matching name has another owner"))
}

pub(crate) fn missing(resource: &str) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

pub(crate) fn refused(resource: &str, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
