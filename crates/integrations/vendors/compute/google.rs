use core::net::IpAddr;

use futures::future::join;
use futures::{StreamExt, TryStreamExt};
use google_cloud_auth::credentials::Credentials;
use google_cloud_compute_v1::client::{GlobalOperations, Instances, RegionOperations, ZoneOperations, Zones};
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::{
    AccessConfig, AttachedDisk, AttachedDiskInitializeParams, InstancesSetLabelsRequest, InstancesSetMachineTypeRequest, Metadata, NetworkInterface, Operation, access_config, attached_disk, metadata,
    operation,
};
use google_cloud_gax::paginator::ItemPaginator;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;
use zirbana_document::provider::google::{Compute, Launch};

use super::{ALLOCATION_LABEL, AllocationError, Instance, PowerState};
use crate::account::Provider;
use crate::capacity::{Hardware, google};
use crate::error::{VendorsError, sdk};

pub mod addresses;
pub mod storage;

// --- [ALLOCATION] -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub name: String,
    pub operation: Option<String>,
    pub instance: Option<u64>,
}

impl Receipt {
    #[must_use]
    pub fn id(&self) -> &str { &self.name }
}

fn allocation_name(identity: Uuid) -> String { format!("vm-{}", identity.simple()) }

pub(super) async fn client(credential: Credentials) -> Result<Instances, VendorsError> {
    Instances::builder().with_credentials(credential).build().await.map_err(sdk(Provider::Google, "open the Compute Engine Instances client"))
}

async fn operations(credential: Credentials) -> Result<ZoneOperations, VendorsError> {
    ZoneOperations::builder().with_credentials(credential).build().await.map_err(sdk(Provider::Google, "open the Compute Engine Zone Operations client"))
}

pub async fn allocate(
    spec: &Compute,
    launch: &Launch,
    name: &str,
    identity: Uuid,
    public_key: &str,
    attachment: Option<(&str, &str)>,
    forwarding: bool,
    credential: Credentials,
) -> Result<Receipt, AllocationError> {
    let client = client(credential).await.map_err(AllocationError::Rejected)?;
    let id = allocation_name(identity);
    let (network, subnetwork) = binding(spec, launch, attachment).map_err(AllocationError::Rejected)?;
    let interface =
        NetworkInterface::new().set_network(network).set_or_clear_subnetwork(subnetwork).set_access_configs(launch.external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)));
    let boot = AttachedDisk::new().set_boot(true).set_auto_delete(false).set_initialize_params(AttachedDiskInitializeParams::new().set_source_image(&launch.image));
    let body = google_cloud_compute_v1::model::Instance::new()
        .set_name(&id)
        .set_description(name)
        .set_machine_type(machine_type(spec))
        .set_can_ip_forward(forwarding)
        .set_labels([(ALLOCATION_LABEL, identity.to_string())])
        .set_metadata(Metadata::new().set_items([
            metadata::Items::new().set_key("ssh-keys").set_value(format!("{}:{public_key}", launch.user.as_ref())),
            metadata::Items::new().set_key("block-project-ssh-keys").set_value("TRUE"),
        ]))
        .set_disks([boot])
        .set_network_interfaces([interface]);
    let submitted = client.insert().set_project(&spec.project).set_zone(&spec.zone).set_request_id(identity.to_string()).set_body(body).send().await.map_err(|error| {
        let status = error.http_status_code();
        let error = sdk(Provider::Google, "insert the Compute Engine instance")(error);
        match status {
            Some(400 | 401 | 403 | 404 | 422) => AllocationError::Rejected(error),
            _ => AllocationError::Unconfirmed(error),
        }
    })?;
    receipt(id, submitted, None, identity).map_err(AllocationError::Unconfirmed)
}

pub async fn recover(spec: &Compute, _name: &str, identity: Uuid, credential: Credentials) -> Result<Option<Receipt>, VendorsError> {
    let id = allocation_name(identity);
    match describe(spec, &id, &client(credential.clone()).await?).await? {
        Some(instance) if instance.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()) => Ok(Some(Receipt { name: id, operation: None, instance: instance.id })),
        Some(_) => Err(sdk(Provider::Google, "recover the Compute Engine allocation")(format!("{id} does not belong to allocation {identity}"))),
        None => {
            let operations = operations(credential).await?;
            let request = identity.to_string();
            let target = format!("zones/{}/instances/{id}", spec.zone);
            let found = operations
                .list()
                .set_project(&spec.project)
                .set_zone(&spec.zone)
                .set_filter(format!("clientOperationId = \"{request}\""))
                .by_item()
                .into_stream()
                .try_filter(|operation| {
                    futures::future::ready(operation.client_operation_id.as_deref() == Some(request.as_str()) && operation.target_link.as_deref().is_some_and(|link| resource(spec, link) == target))
                })
                .take(2)
                .try_collect::<Vec<_>>()
                .await
                .map_err(sdk(Provider::Google, "recover the Compute Engine launch operation"))?;
            match found.into_iter().at_most_one() {
                Ok(operation) => operation
                    .map(|operation| {
                        let _ready = status(&operation)?;
                        receipt(id, operation, None, identity)
                    })
                    .transpose(),
                Err(_) => Err(sdk(Provider::Google, "recover the Compute Engine launch operation")(format!("more than one operation matches {identity} and {id}"))),
            }
        }
    }
}

pub async fn ready(spec: &Compute, receipt: &Receipt, credential: Credentials) -> Result<bool, VendorsError> {
    match receipt.operation.as_deref() {
        None => Ok(true),
        Some(operation) => operation_ready(&spec.project, OperationScope::Zone(&spec.zone), operation, credential).await,
    }
}

pub(super) enum OperationScope<'location> {
    Zone(&'location str),
    Region(&'location str),
    Global,
}

pub(super) async fn operation_ready(project: &str, scope: OperationScope<'_>, operation: &str, credential: Credentials) -> Result<bool, VendorsError> {
    let connect = sdk(Provider::Google, "open the Compute Engine operations client");
    let read = sdk(Provider::Google, "read the Compute Engine operation");
    let found = match scope {
        OperationScope::Zone(zone) => operations(credential).await?.get().set_project(project).set_zone(zone).set_operation(operation).send().await,
        OperationScope::Region(region) =>
            RegionOperations::builder().with_credentials(credential).build().await.map_err(connect)?.get().set_project(project).set_region(region).set_operation(operation).send().await,
        OperationScope::Global => GlobalOperations::builder().with_credentials(credential).build().await.map_err(connect)?.get().set_project(project).set_operation(operation).send().await,
    }
    .map_err(read)?;
    (found.name.as_deref() == Some(operation))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine operation")(format!("the response did not identify operation {operation}")))?;
    status(&found)
}

pub async fn ready_allocation(spec: &Compute, receipt: &Receipt, credential: Credentials) -> Result<bool, VendorsError> {
    match ready(spec, receipt, credential.clone()).await {
        Err(VendorsError::Sdk { ref source, .. }) if source.downcast_ref::<google_cloud_gax::error::Error>().and_then(google_cloud_gax::error::Error::http_status_code) == Some(404) => {
            let client = client(credential).await?;
            let Some(found) = describe(spec, &receipt.name, &client).await? else { return Ok(false) };
            let ownership =
                receipt.name.strip_prefix("vm-").and_then(|name| Uuid::parse_str(name).ok()).ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine allocation")(receipt.name.clone()))?;
            let instance = receipt.instance.or(found.id).ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine allocation")(receipt.name.clone()))?;
            require_identity(&receipt.name, instance, &found)?;
            require_owner(&receipt.name, ownership, &found)?;
            Ok(matches!(found.status, Some(Status::Running | Status::Terminated | Status::Stopped | Status::Suspended)))
        }
        result => result,
    }
}

pub(super) fn status(operation: &Operation) -> Result<bool, VendorsError> {
    let errors = operation.error.as_ref().map(|error| error.errors.as_slice()).unwrap_or_default();
    match (operation.status.as_ref(), operation.http_error_status_code, errors) {
        (_, Some(_), _) | (_, _, [_, ..]) => Err(sdk(Provider::Google, "complete the Compute Engine operation")(format!(
            "{}: {:?}, {:?}",
            operation.name.as_deref().unwrap_or("unidentified operation"),
            operation.http_error_message,
            errors
        ))),
        (Some(operation::Status::Done), _, _) => Ok(true),
        (Some(operation::Status::Pending | operation::Status::Running), _, _) => Ok(false),
        (status, _, _) => Err(sdk(Provider::Google, "identify the Compute Engine operation state")(format!("{} returned {status:?}", operation.name.as_deref().unwrap_or("unidentified operation")))),
    }
}

fn binding<'a>(spec: &Compute, launch: &'a Launch, attachment: Option<(&'a str, &'a str)>) -> Result<(&'a str, Option<&'a str>), VendorsError> {
    let mismatch = |reason| sdk(Provider::Google, "resolve the Compute Engine launch network")(reason);
    match (launch.network.as_deref(), launch.subnetwork.as_deref(), attachment) {
        (network, subnet, Some((vpc, bound))) => {
            let () = (network.is_none_or(|network| resource(spec, network) == resource(spec, vpc)) && subnet.is_none_or(|subnet| resource(spec, subnet) == resource(spec, bound)))
                .then_some(())
                .ok_or_else(|| mismatch(format!("declared {network:?}/{subnet:?} differs from prepared {vpc}/{bound}")))?;
            Ok((vpc, Some(bound)))
        }
        (Some(network), subnet, None) => Ok((network, subnet)),
        (None, _, None) => Err(mismatch("no explicit VPC or prepared network attachment".to_owned())),
    }
}

pub(super) fn resource<'a>(spec: &Compute, url: &'a str) -> &'a str {
    let path = url.strip_prefix("https://compute.googleapis.com/compute/v1/").or_else(|| url.strip_prefix("https://www.googleapis.com/compute/v1/")).unwrap_or(url);
    match path.strip_prefix("projects/").and_then(|path| path.split_once('/')) {
        Some((project, path)) if project == spec.project => path,
        _ => path,
    }
}

fn machine_type(spec: &Compute) -> String { format!("zones/{}/machineTypes/{}", spec.zone, spec.machine_type) }

pub(super) fn receipt(name: String, operation: Operation, instance: Option<u64>, identity: Uuid) -> Result<Receipt, VendorsError> {
    let request = identity.to_string();
    let missing = || sdk(Provider::Google, "read the Compute Engine operation receipt")(format!("request {request} for {name} did not return matching operation evidence"));
    let () = (operation.client_operation_id.as_ref().is_none_or(|id| id == &request) && instance.zip(operation.target_id).is_none_or(|(expected, actual)| expected == actual))
        .then_some(())
        .ok_or_else(missing)?;
    let operation_name = operation.name.as_ref().filter(|id| !id.is_empty()).ok_or_else(missing)?.clone();
    Ok(Receipt { name, operation: Some(operation_name), instance: operation.target_id.or(instance) })
}

// --- [OPERATIONS] -----------------------------------------------------------------------

pub async fn adopt(spec: &Compute, id: &str, instance: u64, ownership: Uuid, credential: Credentials) -> Result<Option<Receipt>, VendorsError> {
    let client = client(credential).await?;
    let current = existing(spec, id, instance, &client).await?;
    let owner = ownership.to_string();
    match current.labels.get(ALLOCATION_LABEL) {
        Some(label) if label == &owner => Ok(None),
        Some(label) => Err(sdk(Provider::Google, "adopt the Compute Engine instance")(format!("{id} already has recorded owner {label}"))),
        None => {
            let fingerprint = current.label_fingerprint.ok_or_else(|| sdk(Provider::Google, "read the Compute Engine label fingerprint")(id.to_owned()))?;
            let submitted = client
                .set_labels()
                .set_project(&spec.project)
                .set_zone(&spec.zone)
                .set_instance(id)
                .set_request_id(&owner)
                .set_body(InstancesSetLabelsRequest::new().set_label_fingerprint(fingerprint).set_labels(current.labels.into_iter().chain([(ALLOCATION_LABEL.to_owned(), owner)])))
                .send()
                .await
                .map_err(sdk(Provider::Google, "adopt the Compute Engine instance"))?;
            receipt(id.to_owned(), submitted, Some(instance), ownership).map(Some)
        }
    }
}

pub async fn adopted(spec: &Compute, id: &str, instance: u64, ownership: Uuid, credential: Credentials) -> Result<bool, VendorsError> {
    let current = existing(spec, id, instance, &client(credential).await?).await?;
    Ok(current.labels.get(ALLOCATION_LABEL) == Some(&ownership.to_string()))
}

pub async fn power(spec: &Compute, target @ (id, instance, _): (&str, u64, Uuid), running: bool, identity: Uuid, credential: Credentials) -> Result<Option<Receipt>, VendorsError> {
    let client = client(credential).await?;
    let current = owned(spec, target, &client).await?;
    let request = identity.to_string();
    let submitted = match (current.status, running) {
        (Some(Status::Running | Status::Provisioning | Status::Staging), true) | (Some(Status::Terminated | Status::Stopped | Status::Stopping | Status::PendingStop), false) => Ok(None),
        (Some(Status::Terminated | Status::Stopped), true) => client
            .start()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_request_id(&request)
            .send()
            .await
            .map(Some)
            .map_err(sdk(Provider::Google, "start the Compute Engine instance")),
        (Some(Status::Running), false) => client
            .stop()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_request_id(&request)
            .set_or_clear_discard_local_ssd(current.disks.iter().any(|disk| disk.r#type.as_ref() == Some(&attached_disk::Type::Scratch)).then_some(false))
            .send()
            .await
            .map(Some)
            .map_err(sdk(Provider::Google, "stop the Compute Engine instance")),
        (state, _) => Err(sdk(Provider::Google, "change the Compute Engine instance's power state")(format!("{id} is {state:?}"))),
    }?;
    submitted.map(|operation| receipt(id.to_owned(), operation, Some(instance), identity)).transpose()
}

pub async fn resize(spec: &Compute, target @ (id, instance, _): (&str, u64, Uuid), identity: Uuid, credential: Credentials) -> Result<Option<Receipt>, VendorsError> {
    let client = client(credential).await?;
    let current = owned(spec, target, &client).await?;
    let desired = machine_type(spec);
    match (current.machine_type.as_deref().map(|link| resource(spec, link)), current.status) {
        (Some(current), _) if current == desired => Ok(None),
        (_, Some(Status::Terminated | Status::Stopped)) => client
            .set_machine_type()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_request_id(identity.to_string())
            .set_body(InstancesSetMachineTypeRequest::new().set_machine_type(desired))
            .send()
            .await
            .map_err(sdk(Provider::Google, "resize the stopped Compute Engine instance"))
            .and_then(|operation| receipt(id.to_owned(), operation, Some(instance), identity).map(Some)),
        (_, state) => Err(sdk(Provider::Google, "resize the Compute Engine instance")(format!("{id} must be stopped, found {state:?}"))),
    }
}

pub async fn retire(spec: &Compute, (id, instance, ownership): (&str, u64, Uuid), storage: StorageDisposition, identity: Uuid, credential: Credentials) -> Result<Option<Receipt>, VendorsError> {
    let client = client(credential).await?;
    match describe(spec, id, &client).await? {
        None => Ok(None),
        Some(current) => {
            let () = require_identity(id, instance, &current)?;
            let () = require_owner(id, ownership, &current)?;
            let delete = storage == StorageDisposition::Delete;
            match current.status {
                Some(Status::Terminated | Status::Stopped)
                    if current.disks.iter().all(|disk| match disk.r#type.as_ref() {
                        Some(attached_disk::Type::Persistent) | None => disk.auto_delete == Some(delete),
                        Some(attached_disk::Type::Scratch) => delete,
                        _ => false,
                    }) =>
                    client
                        .delete()
                        .set_project(&spec.project)
                        .set_zone(&spec.zone)
                        .set_instance(id)
                        .set_request_id(identity.to_string())
                        .send()
                        .await
                        .map_err(sdk(Provider::Google, "retire the stopped Compute Engine instance"))
                        .and_then(|operation| receipt(id.to_owned(), operation, Some(instance), identity).map(Some)),
                Some(Status::Stopping | Status::PendingStop | Status::Deprovisioning) => Ok(None),
                _ => Err(sdk(Provider::Google, "retire the Compute Engine instance")(format!("{id} must be stopped with each disk configured for {storage:?}"))),
            }
        }
    }
}

pub async fn retired(spec: &Compute, (id, instance, ownership): (&str, u64, Uuid), credential: Credentials) -> Result<bool, VendorsError> {
    match describe(spec, id, &client(credential).await?).await? {
        None => Ok(true),
        Some(current) => {
            require_identity(id, instance, &current)?;
            require_owner(id, ownership, &current).map(|()| false)
        }
    }
}

async fn describe(spec: &Compute, id: &str, client: &Instances) -> Result<Option<google_cloud_compute_v1::model::Instance>, VendorsError> {
    match client.get().set_project(&spec.project).set_zone(&spec.zone).set_instance(id).send().await {
        Ok(instance) if instance.name.as_deref() == Some(id) => Ok(Some(instance)),
        Ok(_) => Err(sdk(Provider::Google, "identify the Compute Engine instance")(format!("provider returned a different name from {id}"))),
        Err(error) if error.http_status_code() == Some(404) => Ok(None),
        Err(error) => Err(sdk(Provider::Google, "read the Compute Engine instance")(error)),
    }
}

pub(super) async fn existing(spec: &Compute, id: &str, instance: u64, client: &Instances) -> Result<google_cloud_compute_v1::model::Instance, VendorsError> {
    let current = describe(spec, id, client).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Google, id: id.to_owned() })?;
    let () = require_identity(id, instance, &current)?;
    Ok(current)
}

fn require_identity(id: &str, expected: u64, found: &google_cloud_compute_v1::model::Instance) -> Result<(), VendorsError> {
    (found.id == Some(expected)).then_some(()).ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine instance")(format!("{id} has numeric ID {:?}, expected {expected}", found.id)))
}

async fn owned(spec: &Compute, (id, instance, ownership): (&str, u64, Uuid), client: &Instances) -> Result<google_cloud_compute_v1::model::Instance, VendorsError> {
    let found = existing(spec, id, instance, client).await?;
    require_owner(id, ownership, &found)?;
    Ok(found)
}

fn require_owner(id: &str, ownership: Uuid, instance: &google_cloud_compute_v1::model::Instance) -> Result<(), VendorsError> {
    (instance.labels.get(ALLOCATION_LABEL) == Some(&ownership.to_string()))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Google, "observe Compute Engine instance ownership")(format!("{id} does not belong to {ownership}")))
}

pub(super) async fn observe(spec: &Compute, id: &str, credential: Credentials) -> Result<Instance, VendorsError> {
    let provider = Provider::Google;
    let instances = client(credential.clone()).await?;
    let found = describe(spec, id, &instances).await?.ok_or_else(|| VendorsError::MissingInstance { provider, id: id.to_owned() })?;
    let missing = |field| sdk(provider, "read Compute Engine instance details")(format!("{id} has no {field}"));
    let name = |link: Option<&str>| link?.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned);
    let zone = name(found.zone.as_deref()).ok_or_else(|| missing("zone"))?;
    let instance_id = found.id.ok_or_else(|| missing("numeric instance ID"))?;
    let size = name(found.machine_type.as_deref()).ok_or_else(|| missing("machine type"))?;
    let status = found.status.as_ref().ok_or_else(|| missing("status"))?;
    let state = status.name().ok_or_else(|| missing("status name"))?.to_owned();
    let location = async {
        let zones = Zones::builder().with_credentials(credential.clone()).build().await.map_err(sdk(provider, "open the Compute Engine Zones client"))?;
        zones.get().set_project(&spec.project).set_zone(&zone).send().await.map_err(sdk(provider, "read the Compute Engine instance's zone"))
    };
    let (location, machine_type) = join(location, google::specification(credential.clone(), &spec.project, &zone, &size)).await;
    let location = location?;
    let region = name(location.region.as_deref()).ok_or_else(|| missing("region"))?;
    let external = found
        .network_interfaces
        .iter()
        .flat_map(|nic| nic.access_configs.iter().chain(&nic.ipv_6_access_configs))
        .flat_map(|config| config.nat_ip.as_deref().into_iter().chain(config.external_ipv_6.as_deref()));
    let internal = found.network_interfaces.iter().flat_map(|nic| nic.network_ip.as_deref().into_iter().chain(nic.ipv_6_address.as_deref()));
    let addresses = external
        .map(Either::Left)
        .chain(internal.map(Either::Right))
        .filter(|ip| !ip.as_ref().into_inner().is_empty())
        .map(|ip| ip.map_either(str::parse::<IpAddr>, str::parse::<IpAddr>).factor_err())
        .collect::<Result<Vec<_>, _>>()
        .map_err(sdk(provider, "decode a Compute Engine instance address"))?;
    let (public, private) = addresses.into_iter().unique().partition_map(core::convert::identity);
    let hardware = machine_type
        .and_then(|machine_type| machine_type.ok_or_else(|| VendorsError::MissingOffering { provider, sku: size.clone(), location: zone.clone() }))
        .as_ref()
        .map_or_else(Hardware::unread, google::hardware);
    let gpus = match found.guest_accelerators.as_slice() {
        [] => hardware.gpus,
        cards => cards.iter().try_fold(0_u32, |total, device| total.checked_add(device.accelerator_count?.try_into().ok()?)),
    };
    let vcpus = found.advanced_machine_features.as_ref().map_or(hardware.vcpus, |features| match (features.visible_core_count, features.threads_per_core) {
        (None, None) => hardware.vcpus,
        (Some(cores), Some(threads)) => u32::try_from(cores).ok()?.checked_mul(threads.try_into().ok()?).filter(|&cpus| cpus > 0),
        _ => None,
    });
    let power = match status {
        Status::Running => PowerState::Running,
        Status::Stopped | Status::Terminated => PowerState::Stopped,
        Status::Suspended => PowerState::Suspended,
        Status::Deprovisioning | Status::Pending | Status::PendingStop | Status::Provisioning | Status::Repairing | Status::Staging | Status::Stopping | Status::Suspending =>
            PowerState::Transitioning,
        _ => PowerState::Unknown,
    };
    Ok(Instance { id: instance_id.to_string(), state, power, region, zone: Some(zone), size, hardware: Hardware { vcpus, gpus, ..hardware }, public, private })
}
