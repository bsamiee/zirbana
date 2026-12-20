use google_cloud_compute_v1::client::{Networks, Subnetworks};
use google_cloud_compute_v1::model::{Network, Subnetwork};
use google_cloud_lro::Poller;
use ipnet::Ipv4Net;
use reqwest::StatusCode;
use uuid::Uuid;

use super::{Error, Instance};
use crate::account::{Accounts, Provider};
use crate::error::sdk;

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts<'_>, project: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let networks = Networks::builder().with_credentials(accounts.google(owner).await?).build().await.map_err(sdk(Provider::Google, "connect to Compute Networks"))?;
    network(&networks, project, owner, existing).await
}

pub(super) async fn create(accounts: &Accounts<'_>, project: &str, owner: &str, attempt: Uuid) -> Result<Instance, Error> {
    let networks = Networks::builder().with_credentials(accounts.google(owner).await?).build().await.map_err(sdk(Provider::Google, "connect to Compute Networks"))?;
    let request = Network::new().set_name(owner).set_description(owner).set_auto_create_subnetworks(false);
    networks.insert().set_project(project).set_request_id(attempt.to_string()).set_body(request).poller().until_done().await.map_err(sdk(Provider::Google, "create the VPC"))?;
    network(&networks, project, owner, None).await?.ok_or_else(|| missing(owner))
}

async fn network(client: &Networks, project: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let name = existing.unwrap_or(owner);
    let observed = read(client.get().set_project(project).set_network(name).send().await, "read the VPC")?;
    observed
        .map(|observed| {
            belongs(owner, existing.is_some(), observed.description.as_deref())?;
            (observed.auto_create_subnetworks == Some(false)).ok_or_else(|| refuse(owner, "the network is outside custom subnet mode"))?;
            instance(owner, observed.self_link, observed.id, observed.internal_ipv_6_range)
        })
        .transpose()
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts<'_>, project: &str, region: &str, parent: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let subnets = Subnetworks::builder().with_credentials(accounts.google(owner).await?).build().await.map_err(sdk(Provider::Google, "connect to Compute Subnetworks"))?;
    segment(&subnets, project, region, parent, owner, existing).await
}

pub(super) async fn create_subnet(accounts: &Accounts<'_>, project: &str, region: &str, parent: &str, owner: &str, block: Ipv4Net, attempt: Uuid) -> Result<Instance, Error> {
    let subnets = Subnetworks::builder().with_credentials(accounts.google(owner).await?).build().await.map_err(sdk(Provider::Google, "connect to Compute Subnetworks"))?;
    let request = Subnetwork::new().set_name(owner).set_description(owner).set_network(parent).set_ip_cidr_range(block.to_string());
    subnets
        .insert()
        .set_project(project)
        .set_region(region)
        .set_request_id(attempt.to_string())
        .set_body(request)
        .poller()
        .until_done()
        .await
        .map_err(sdk(Provider::Google, "create the subnetwork"))?;
    segment(&subnets, project, region, parent, owner, None).await?.ok_or_else(|| missing(owner))
}

async fn segment(client: &Subnetworks, project: &str, region: &str, parent: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, Error> {
    let name = existing.unwrap_or(owner);
    let observed = read(client.get().set_project(project).set_region(region).set_subnetwork(name).send().await, "read the subnetwork")?;
    observed
        .map(|observed| {
            belongs(owner, existing.is_some(), observed.description.as_deref())?;
            (observed.network.as_deref() == Some(parent)).ok_or_else(|| refuse(name, "the subnetwork belongs to a different VPC"))?;
            let prefixes = observed
                .ip_cidr_range
                .into_iter()
                .chain(observed.internal_ipv_6_prefix)
                .chain(observed.external_ipv_6_prefix)
                .chain(observed.secondary_ip_ranges.into_iter().flat_map(|range| range.ip_cidr_range));
            instance(name, observed.self_link, observed.id, prefixes)
        })
        .transpose()
}

// --- [OBSERVATIONS] --------------------------------------------------------------------

fn read<T>(result: Result<T, google_cloud_gax::error::Error>, operation: &'static str) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.http_status_code() == Some(StatusCode::NOT_FOUND.as_u16()) => Ok(None),
        Err(error) => Err(sdk(Provider::Google, operation)(error).into()),
    }
}

fn instance(owner: &str, id: Option<String>, identity: Option<u64>, prefixes: impl IntoIterator<Item = String>) -> Result<Instance, Error> {
    let (id, identity) = id.zip(identity).ok_or_else(|| missing(owner))?;
    let prefixes = prefixes.into_iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(sdk(Provider::Google, "decode prefixes"))?;
    Ok(Instance { id, identity: identity.to_string(), prefixes, ready: true })
}

fn belongs(owner: &str, adopted: bool, observed: Option<&str>) -> Result<(), Error> {
    (adopted || observed == Some(owner)).ok_or_else(|| refuse(owner, "the matching name belongs to a different owner"))
}

fn missing(resource: &str) -> Error { Error::Incomplete { provider: Provider::Google, resource: resource.to_owned() } }

fn refuse(resource: &str, reason: &'static str) -> Error { Error::Configuration { provider: Provider::Google, resource: resource.to_owned(), reason } }

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(super) mod routes;
