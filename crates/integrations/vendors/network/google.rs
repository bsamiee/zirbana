use google_cloud_compute_v1::client::{Networks, Subnetworks};
use google_cloud_compute_v1::model::{Network, Operation, Subnetwork, subnetwork};
use google_cloud_gax::options::RequestOptionsBuilder;
use ipnet::Ipv4Net;
use reqwest::StatusCode;
use uuid::Uuid;

use super::{Instance, OperationScope, Outcome, Receipt};
use crate::account::{Accounts, Provider};
use crate::errors::{VendorsError, sdk};

// --- [NETWORKS] ------------------------------------------------------------------------

pub(super) async fn observe(accounts: &Accounts, project: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let networks = accounts.google(owner).await?.networks().await?;
    network(&networks, project, owner, existing).await
}

pub(super) async fn create(accounts: &Accounts, project: &str, owner: &str, attempt: Uuid) -> Result<Outcome<Instance>, VendorsError> {
    let networks = accounts.google(owner).await?.networks().await?;
    let request = Network::new().set_name(owner).set_description(ownership(owner, attempt)).set_auto_create_subnetworks(false);
    let operation = networks
        .insert()
        .set_project(project)
        .set_request_id(attempt.to_string())
        .with_idempotency(true)
        .set_body(request)
        .send()
        .await
        .map_err(sdk(Provider::Google, "create the VPC"))
        .map_err(VendorsError::mutation)?;
    let (done, receipt) = submitted(project, OperationScope::Global, owner, attempt, operation)?;
    if done {
        Ok(match network(&networks, project, owner, None).await {
            Ok(Some(network)) => Outcome::Ready(network),
            _ => receipt.pending(owner),
        })
    } else {
        Ok(receipt.pending(owner))
    }
}

async fn network(client: &Networks, project: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let (name, expected) = resource_name(project, None, existing.unwrap_or(owner), owner)?;
    let observed = read(client.get().set_project(project).set_network(name).send().await, "read the VPC")?;
    observed
        .map(|observed| {
            belongs(owner, existing.is_some(), observed.description.as_deref())?;
            (observed.name.as_deref() == Some(name) && observed.self_link.as_deref().is_some_and(|link| path(link) == expected) && observed.auto_create_subnetworks == Some(false))
                .then_some(())
                .ok_or_else(|| refuse(owner, "the network is outside the selected project or custom subnet mode"))?;
            instance(owner, observed.self_link, observed.id, observed.internal_ipv_6_range, true)
        })
        .transpose()
}

// --- [SUBNETS] -------------------------------------------------------------------------

pub(super) async fn subnet(accounts: &Accounts, project: &str, region: &str, parent: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let subnets = accounts.google(owner).await?.subnetworks().await?;
    segment(&subnets, project, region, parent, owner, existing).await
}

pub(super) async fn create_subnet(accounts: &Accounts, project: &str, region: &str, parent: &str, owner: &str, block: Ipv4Net, attempt: Uuid) -> Result<Outcome<Instance>, VendorsError> {
    let subnets = accounts.google(owner).await?.subnetworks().await?;
    let request = Subnetwork::new().set_name(owner).set_description(ownership(owner, attempt)).set_network(parent).set_ip_cidr_range(block.to_string());
    let operation = subnets
        .insert()
        .set_project(project)
        .set_region(region)
        .set_request_id(attempt.to_string())
        .with_idempotency(true)
        .set_body(request)
        .send()
        .await
        .map_err(sdk(Provider::Google, "create the subnetwork"))
        .map_err(VendorsError::mutation)?;
    let (done, receipt) = submitted(project, OperationScope::Region(region.to_owned()), owner, attempt, operation)?;
    if done {
        Ok(match segment(&subnets, project, region, parent, owner, None).await {
            Ok(Some(subnet)) => Outcome::Ready(subnet),
            _ => receipt.pending(owner),
        })
    } else {
        Ok(receipt.pending(owner))
    }
}

async fn segment(client: &Subnetworks, project: &str, region: &str, parent: &str, owner: &str, existing: Option<&str>) -> Result<Option<Instance>, VendorsError> {
    let (name, expected) = resource_name(project, Some(region), existing.unwrap_or(owner), owner)?;
    let observed = read(client.get().set_project(project).set_region(region).set_subnetwork(name).send().await, "read the subnetwork")?;
    observed
        .map(|observed| {
            belongs(owner, existing.is_some(), observed.description.as_deref())?;
            (observed.name.as_deref() == Some(name)
                && observed.self_link.as_deref().is_some_and(|link| path(link) == expected)
                && observed.network.as_deref().is_some_and(|link| path(link) == path(parent)))
            .then_some(())
            .ok_or_else(|| refuse(owner, "the subnetwork belongs to a different VPC or region"))?;
            let prefixes = observed
                .ip_cidr_range
                .into_iter()
                .chain(observed.internal_ipv_6_prefix)
                .chain(observed.external_ipv_6_prefix)
                .chain(observed.secondary_ip_ranges.into_iter().filter_map(|range| range.ip_cidr_range));
            instance(owner, observed.self_link, observed.id, prefixes, observed.state.as_ref().is_none_or(|state| *state == subnetwork::State::Ready))
        })
        .transpose()
}

pub(super) async fn retire(accounts: &Accounts, project: &str, region: Option<&str>, id: &str, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let (name, _) = resource_name(project, region, id, id)?;
    let session = accounts.google(id).await?;
    let request = attempt.to_string();
    let (operation, scope) = match region {
        Some(region) => (
            session.subnetworks().await?.delete().set_project(project).set_region(region).set_subnetwork(name).set_request_id(request).with_idempotency(true).send().await,
            OperationScope::Region(region.to_owned()),
        ),
        None => (session.networks().await?.delete().set_project(project).set_network(name).set_request_id(request).with_idempotency(true).send().await, OperationScope::Global),
    };
    submitted(project, scope, id, attempt, operation.map_err(sdk(Provider::Google, "retire the owned Compute Engine network")).map_err(VendorsError::mutation)?).map(|(_, receipt)| receipt)
}

// --- [OBSERVATIONS] --------------------------------------------------------------------

fn read<T>(result: Result<T, google_cloud_gax::error::Error>, operation: &'static str) -> Result<Option<T>, VendorsError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.http_status_code() == Some(StatusCode::NOT_FOUND.as_u16()) => Ok(None),
        Err(error) => Err(sdk(Provider::Google, operation)(error)),
    }
}

fn instance(owner: &str, id: Option<String>, identity: Option<u64>, prefixes: impl IntoIterator<Item = String>, ready: bool) -> Result<Instance, VendorsError> {
    let (id, identity) = id.zip(identity).ok_or_else(|| missing(owner))?;
    let prefixes = prefixes.into_iter().map(|range| range.parse()).collect::<Result<_, _>>().map_err(sdk(Provider::Google, "decode prefixes"))?;
    Ok(Instance { id, identity: identity.to_string(), revision: None, prefixes, ready })
}

fn belongs(owner: &str, adopted: bool, observed: Option<&str>) -> Result<(), VendorsError> {
    (adopted || observed.is_some_and(|description| description.lines().next() == Some(owner))).then_some(()).ok_or_else(|| refuse(owner, "the matching name belongs to a different owner"))
}

fn ownership(owner: &str, attempt: Uuid) -> String { format!("{owner}\n{attempt}") }

pub(super) fn path(link: &str) -> &str { link.strip_prefix("https://www.googleapis.com/compute/v1/").or_else(|| link.strip_prefix("https://compute.googleapis.com/compute/v1/")).unwrap_or(link) }

pub(super) fn submitted(project: &str, scope: OperationScope, resource: &str, attempt: Uuid, operation: Operation) -> Result<(bool, Receipt), VendorsError> {
    let missing = || sdk(Provider::Google, "read the Compute Engine operation receipt")(format!("{resource} omitted the native operation for {attempt}")).unconfirmed();
    let () = operation.client_operation_id.as_deref().is_none_or(|returned| returned == attempt.to_string()).then_some(()).ok_or_else(missing)?;
    let name = operation.name.as_deref().filter(|name| !name.is_empty()).ok_or_else(missing)?.to_owned();
    let operation = operation.to_result().map_err(sdk(Provider::Google, "complete the Compute Engine operation"))?;
    let done = crate::compute::google::status(operation).map_err(VendorsError::unconfirmed)?;
    Ok((done, Receipt::Google { project: project.to_owned(), scope, operation: name }))
}

fn resource_name<'input>(project: &str, region: Option<&str>, native: &'input str, resource: &str) -> Result<(&'input str, String), VendorsError> {
    let name = native.rsplit('/').next().filter(|name| !matches!(*name, "" | "." | "..")).ok_or_else(|| missing(resource))?;
    let (expected, reason) = match region {
        Some(region) => (format!("projects/{project}/regions/{region}/subnetworks/{name}"), "the subnetwork belongs to a different VPC or region"),
        None => (format!("projects/{project}/global/networks/{name}"), "the network is outside the selected project or custom subnet mode"),
    };
    (!native.contains('/') || path(native) == expected).then_some((name, expected)).ok_or_else(|| refuse(resource, reason))
}

fn missing(resource: &str) -> VendorsError { VendorsError::Incomplete { provider: Provider::Google, resource: resource.to_owned() } }

fn refuse(resource: &str, reason: &'static str) -> VendorsError { VendorsError::Configuration { provider: Provider::Google, resource: resource.to_owned(), reason } }

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(super) mod routes;
