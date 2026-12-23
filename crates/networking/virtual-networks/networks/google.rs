use futures::future::OptionFuture;
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::subnetwork::State;
use google_cloud_compute_v1::model::{self, Subnetwork};
use google_cloud_gax::error::Error;
use google_cloud_gax::options::RequestOptionsBuilder;
use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::google::{Client, Location, optional, resource_path};
use zirbana_accounts::{Progress, Provider, ProviderError, google};

use super::{Lookup, Network, NetworkSpec, SubnetSpec, ipv4, is_same};
use crate::operations::{Operation, Outcome, foreign};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Networks {
    pub client: Client,
    pub project: String,
}

impl Networks {
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let held: &google::Operation = operation.try_into()?;
        (held.project == self.project).ok_or_else(|| foreign(PROVIDER, operation))?;
        Progress::from_operation(held.is_finished(&self.client).await)
    }

    // --- [NETWORKS]

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let (name, path) = self.identified(None, subject)?;
        let found = optional(self.vpcs().await?.get().set_project(&self.project).set_network(name).send().await, "read the VPC")?;
        found
            .map(|found| {
                check_owner(lookup, found.description.as_deref())?;
                (found.name.as_deref() == Some(name) && found.self_link.as_deref().is_some_and(|link| resource_path(link) == path) && found.auto_create_subnetworks == Some(false))
                    .ok_or_else(|| refused(subject, "the network is outside the selected project or custom subnet mode"))?;
                network(subject, found.self_link, found.id, found.internal_ipv_6_range, true)
            })
            .transpose()
    }

    pub async fn create(&self, _: &NetworkSpec, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let body = model::Network::new().set_name(owner).set_description(description(owner, request)).set_auto_create_subnetworks(false);
        let answer = self.vpcs().await?.insert().set_project(&self.project).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await;
        let (operation, finished) = self.submitted(Location::Global, owner, request, answer, "create the VPC")?;
        match OptionFuture::from(finished.then(|| self.read(Lookup::Owner(owner)))).await {
            Some(Ok(Some(network))) => Ok(Outcome::Ready(network)),
            Some(Ok(None) | Err(_)) | None => Ok(Outcome::pending(owner, operation)),
        }
    }

    pub(super) async fn delete(&self, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (name, _) = self.identified(None, &network.id)?;
        let answer = self.vpcs().await?.delete().set_project(&self.project).set_network(name).set_request_id(request.to_string()).with_idempotency(true).send().await;
        self.submitted(Location::Global, &network.id, request, answer, "delete the VPC").map(|(operation, _)| Some(operation))
    }

    // --- [SUBNETS]

    pub async fn read_subnet(&self, spec: &SubnetSpec<'_>, lookup: Lookup<'_>) -> Result<Option<Network>, ProviderError> {
        let subject = lookup.subject();
        let region = location(spec, subject)?;
        let (name, path) = self.identified(Some(region), subject)?;
        let found = optional(self.subnetworks().await?.get().set_project(&self.project).set_region(region).set_subnetwork(name).send().await, "read the subnetwork")?;
        found
            .map(|found| {
                check_owner(lookup, found.description.as_deref())?;
                (found.name.as_deref() == Some(name)
                    && found.self_link.as_deref().is_some_and(|link| resource_path(link) == path)
                    && found.network.as_deref().is_some_and(|link| is_same(PROVIDER, link, &spec.parent.id)))
                .ok_or_else(|| refused(subject, "the subnetwork belongs to a different VPC or region"))?;
                let ready = found.state.as_ref().is_none_or(|state| *state == State::Ready);
                let prefixes = found
                    .ip_cidr_range
                    .into_iter()
                    .chain(found.internal_ipv_6_prefix)
                    .chain(found.external_ipv_6_prefix)
                    .chain(found.secondary_ip_ranges.into_iter().filter_map(|range| range.ip_cidr_range));
                network(subject, found.self_link, found.id, prefixes, ready)
            })
            .transpose()
    }

    pub async fn create_subnet(&self, spec: &SubnetSpec<'_>, owner: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
        let region = location(spec, owner)?;
        let range = ipv4(PROVIDER, owner, spec.prefix)?;
        let body = Subnetwork::new().set_name(owner).set_description(description(owner, request)).set_network(&spec.parent.id).set_ip_cidr_range(range.to_string());
        let answer = self.subnetworks().await?.insert().set_project(&self.project).set_region(region).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await;
        let (operation, finished) = self.submitted(Location::Region(region.to_owned()), owner, request, answer, "create the subnetwork")?;
        match OptionFuture::from(finished.then(|| self.read_subnet(spec, Lookup::Owner(owner)))).await {
            Some(Ok(Some(subnet))) => Ok(Outcome::Ready(subnet)),
            Some(Ok(None) | Err(_)) | None => Ok(Outcome::pending(owner, operation)),
        }
    }

    pub(super) async fn delete_subnet(&self, spec: &SubnetSpec<'_>, network: &Network, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let region = location(spec, &network.id)?;
        let (name, _) = self.identified(Some(region), &network.id)?;
        let subnetworks = self.subnetworks().await?;
        let answer = subnetworks.delete().set_project(&self.project).set_region(region).set_subnetwork(name).set_request_id(request.to_string()).with_idempotency(true).send().await;
        self.submitted(Location::Region(region.to_owned()), &network.id, request, answer, "delete the subnetwork").map(|(operation, _)| Some(operation))
    }

    // --- [REQUESTS]

    pub(crate) async fn vpcs(&self) -> Result<client::Networks, ProviderError> { self.client.open(async |credentials| client::Networks::builder().with_credentials(credentials).build().await).await }

    async fn subnetworks(&self) -> Result<client::Subnetworks, ProviderError> { self.client.open(async |credentials| client::Subnetworks::builder().with_credentials(credentials).build().await).await }

    pub(crate) fn submitted(&self, location: Location, resource: &str, request: Uuid, answer: Result<model::Operation, Error>, action: &'static str) -> Result<(Operation, bool), ProviderError> {
        let answer = answer.map_err(ProviderError::sdk(PROVIDER, action)).map_err(ProviderError::mutation)?;
        google::Operation::submitted(&self.project, location, resource, request, answer).map(|(operation, finished)| (Operation::Google(operation), finished))
    }

    fn identified<'id>(&self, region: Option<&str>, id: &'id str) -> Result<(&'id str, String), ProviderError> {
        let name = id.rsplit('/').next().filter(|name| !matches!(*name, "" | "." | "..")).ok_or_else(|| missing(id))?;
        let path = match region {
            Some(region) => format!("projects/{}/regions/{region}/subnetworks/{name}", self.project),
            None => format!("projects/{}/global/networks/{name}", self.project),
        };
        (!id.contains('/') || resource_path(id) == path).ok_or_else(|| refused(id, "the resource belongs to another project or region"))?;
        Ok((name, path))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check_ranges(spec: &NetworkSpec) -> Result<(), ProviderError> {
    match spec.subnets.iter().find(|range| matches!(range, IpNet::V6(_))) {
        Some(range) => Err(ProviderError::configuration(PROVIDER, range, "a subnetwork requires an IPv4 range")),
        None => Ok(()),
    }
}

fn location<'network>(spec: &SubnetSpec<'network>, subject: &str) -> Result<&'network str, ProviderError> { spec.location.ok_or_else(|| refused(subject, "a subnetwork requires a region")) }

fn network(subject: &str, id: Option<String>, identity: Option<u64>, prefixes: impl IntoIterator<Item = String>, ready: bool) -> Result<Network, ProviderError> {
    let (id, identity) = id.zip(identity).ok_or_else(|| missing(subject))?;
    let prefixes = prefixes.into_iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode prefixes"))?;
    Ok(Network { id, identity: identity.to_string(), revision: None, prefixes, ready })
}

fn check_owner(lookup: Lookup<'_>, description: Option<&str>) -> Result<(), ProviderError> {
    match lookup {
        Lookup::Owner(owner) if description.and_then(|text| text.lines().next()) != Some(owner) => Err(refused(owner, "the matching name belongs to a different owner")),
        Lookup::Id(_) | Lookup::Owner(_) => Ok(()),
    }
}

fn description(owner: &str, request: Uuid) -> String { format!("{owner}\n{request}") }

pub(crate) fn missing(resource: &str) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }

pub(crate) fn refused(resource: &str, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
