use core::net::IpAddr;
use std::sync::Arc;

use futures::future::join;
use futures::{StreamExt, TryStreamExt};
use google_cloud_compute_v1::client::{Instances, ZoneOperations};
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::{
    AccessConfig, AttachedDisk, AttachedDiskInitializeParams, InstancesSetLabelsRequest, InstancesSetMachineTypeRequest, Metadata, NetworkInterface, Operation, access_config, attached_disk, metadata,
    operation,
};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;
use zirbana_document::provider::google::{Compute, Launch};

use super::{ALLOCATION_LABEL, Instance, PowerState};
use crate::account::Provider;
use crate::capacity::{Hardware, google};
use crate::error::{VendorsError, sdk};
use crate::google::Session;

mod addresses;
pub(super) mod assets;
mod storage;

// --- [ALLOCATION] -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleReceipt {
    pub name: String,
    pub operation: Option<String>,
    pub instance: Option<u64>,
}

impl GoogleReceipt {
    #[must_use]
    pub fn id(&self) -> &str { &self.name }
}

fn allocation_name(identity: Uuid) -> String { format!("vm-{}", identity.simple()) }

pub(super) async fn client(credential: Arc<Session>) -> Result<Instances, VendorsError> { credential.instances().await }

async fn operations(credential: Arc<Session>) -> Result<ZoneOperations, VendorsError> { credential.zone_operations().await }

pub(super) async fn allocate(spec: &Compute, launch: &Launch, launch_context: super::LaunchContext<'_>, credential: Arc<Session>) -> Result<GoogleReceipt, VendorsError> {
    let super::LaunchContext { name, identity, public_key, attachment, forwarding } = launch_context;
    let client = client(credential).await?;
    let id = allocation_name(identity);
    let (network, subnetwork) = binding(spec, launch, attachment)?;
    let interface = NetworkInterface::new()
        .set_or_clear_network(network)
        .set_or_clear_subnetwork(subnetwork)
        .set_access_configs(launch.external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)));
    let boot = AttachedDisk::new()
        .set_boot(true)
        .set_auto_delete(false)
        .set_initialize_params(AttachedDiskInitializeParams::new().set_source_image(&launch.image).set_labels([(ALLOCATION_LABEL, identity.to_string())]));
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
    let submitted = client
        .insert()
        .set_project(&spec.project)
        .set_zone(&spec.zone)
        .set_request_id(identity.to_string())
        .with_idempotency(true)
        .set_body(body)
        .send()
        .await
        .map_err(sdk(Provider::Google, "insert the Compute Engine instance"))
        .map_err(VendorsError::mutation)?;
    receipt(id, &submitted, None, identity).map_err(VendorsError::unconfirmed)
}

pub(super) async fn recover(spec: &Compute, _name: &str, identity: Uuid, credential: Arc<Session>) -> Result<Option<GoogleReceipt>, VendorsError> {
    let id = allocation_name(identity);
    match describe(spec, &id, &client(credential.clone()).await?).await? {
        Some(instance) if instance.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()) => Ok(Some(GoogleReceipt { name: id, operation: None, instance: instance.id })),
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
                    core::future::ready(
                        operation.operation_type.as_deref() == Some("insert")
                            && operation.client_operation_id.as_deref() == Some(request.as_str())
                            && operation.target_link.as_deref().is_some_and(|link| resource(spec, link) == target),
                    )
                })
                .take(2)
                .try_collect::<Vec<_>>()
                .await
                .map_err(sdk(Provider::Google, "recover the Compute Engine launch operation"))?;
            match found.into_iter().at_most_one() {
                Ok(operation) => operation
                    .map(|operation| {
                        let receipt = receipt(id, &operation, None, identity)?;
                        status(operation).map(|_| receipt)
                    })
                    .transpose(),
                Err(_) => Err(sdk(Provider::Google, "recover the Compute Engine launch operation")(format!("more than one operation matches {identity} and {id}"))),
            }
        }
    }
}

pub(super) async fn ready(spec: &Compute, receipt: &GoogleReceipt, credential: Arc<Session>) -> Result<bool, VendorsError> {
    match receipt.operation.as_deref() {
        None => Ok(true),
        Some(operation) => operation_ready(&spec.project, OperationScope::Zone(&spec.zone), operation, credential).await,
    }
}

pub(crate) enum OperationScope<'location> {
    Zone(&'location str),
    Region(&'location str),
    Global,
}

pub(crate) async fn operation_ready(project: &str, scope: OperationScope<'_>, operation: &str, credential: Arc<Session>) -> Result<bool, VendorsError> {
    let read = sdk(Provider::Google, "read the Compute Engine operation");
    let found = match scope {
        OperationScope::Zone(zone) => operations(credential).await?.get().set_project(project).set_zone(zone).set_operation(operation).send().await,
        OperationScope::Region(region) => credential.region_operations().await?.get().set_project(project).set_region(region).set_operation(operation).send().await,
        OperationScope::Global => credential.global_operations().await?.get().set_project(project).set_operation(operation).send().await,
    }
    .map_err(read)?;
    (found.name.as_deref() == Some(operation))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine operation")(format!("the response did not identify operation {operation}")))?;
    status(found)
}

pub(super) async fn ready_allocation(spec: &Compute, receipt: &GoogleReceipt, credential: Arc<Session>) -> Result<bool, VendorsError> {
    let polled = match receipt.operation.as_deref() {
        Some(operation) => match operation_ready(&spec.project, OperationScope::Zone(&spec.zone), operation, credential.clone()).await {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => None,
            result => Some(result),
        },
        None => None,
    };
    match polled {
        Some(result) => result,
        None => {
            let client = client(credential).await?;
            let Some(found) = describe(spec, &receipt.name, &client).await? else { return Ok(false) };
            let ownership =
                receipt.name.strip_prefix("vm-").and_then(|name| Uuid::parse_str(name).ok()).ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine allocation")(receipt.name.clone()))?;
            let instance = receipt.instance.or(found.id).ok_or_else(|| sdk(Provider::Google, "identify the Compute Engine allocation")(receipt.name.clone()))?;
            require_identity(&receipt.name, instance, &found)?;
            require_owner(&receipt.name, ownership, &found)?;
            Ok(matches!(found.status, Some(Status::Running | Status::Terminated | Status::Stopped | Status::Suspended)))
        }
    }
}

pub(crate) fn status(operation: Operation) -> Result<bool, VendorsError> {
    let operation = operation.to_result().map_err(sdk(Provider::Google, "complete the Compute Engine operation"))?;
    match operation.status {
        Some(operation::Status::Done) => Ok(true),
        Some(operation::Status::Pending | operation::Status::Running) => Ok(false),
        status => Err(sdk(Provider::Google, "identify the Compute Engine operation state")(format!("{} returned {status:?}", operation.name.as_deref().unwrap_or("unidentified operation")))),
    }
}

fn binding<'native>(spec: &Compute, launch: &'native Launch, attachment: Option<(&'native str, &'native str)>) -> Result<(Option<&'native str>, Option<&'native str>), VendorsError> {
    let mismatch = |reason| sdk(Provider::Google, "resolve the Compute Engine launch network")(reason);
    match (launch.network.as_deref(), launch.subnetwork.as_deref(), attachment) {
        (network, subnet, Some((vpc, bound))) => {
            let () = (network.is_none_or(|network| resource(spec, network) == resource(spec, vpc)) && subnet.is_none_or(|subnet| resource(spec, subnet) == resource(spec, bound)))
                .then_some(())
                .ok_or_else(|| mismatch(format!("declared {network:?}/{subnet:?} differs from prepared {vpc}/{bound}")))?;
            Ok((Some(vpc), Some(bound)))
        }
        (network @ Some(_), subnet, None) | (network, subnet @ Some(_), None) => Ok((network, subnet)),
        (None, None, None) => Err(mismatch("no explicit VPC or prepared network attachment".to_owned())),
    }
}

pub(super) fn resource<'native>(spec: &Compute, url: &'native str) -> &'native str {
    let path = url.strip_prefix("https://compute.googleapis.com/compute/v1/").or_else(|| url.strip_prefix("https://www.googleapis.com/compute/v1/")).unwrap_or(url);
    match path.strip_prefix("projects/").and_then(|path| path.split_once('/')) {
        Some((project, path)) if project == spec.project => path,
        _ => path,
    }
}

fn machine_type(spec: &Compute) -> String { format!("zones/{}/machineTypes/{}", spec.zone, spec.machine_type) }

pub(super) fn receipt(name: String, operation: &Operation, instance: Option<u64>, identity: Uuid) -> Result<GoogleReceipt, VendorsError> {
    let request = identity.to_string();
    let missing = || sdk(Provider::Google, "read the Compute Engine operation receipt")(format!("request {request} for {name} did not return matching operation evidence"));
    let () = (operation.client_operation_id.as_ref().is_none_or(|id| id == &request) && instance.zip(operation.target_id).is_none_or(|(expected, actual)| expected == actual))
        .then_some(())
        .ok_or_else(missing)?;
    let operation_name = operation.name.as_ref().filter(|id| !id.is_empty()).ok_or_else(missing)?.clone();
    Ok(GoogleReceipt { name, operation: Some(operation_name), instance: operation.target_id.or(instance) })
}

// --- [OPERATIONS] -----------------------------------------------------------------------

pub(super) async fn adopt(spec: &Compute, id: &str, instance: u64, ownership: Uuid, attempt: Uuid, credential: Arc<Session>) -> Result<Option<GoogleReceipt>, VendorsError> {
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
                .set_request_id(attempt.to_string())
                .with_idempotency(true)
                .set_body(InstancesSetLabelsRequest::new().set_label_fingerprint(fingerprint).set_labels(current.labels.into_iter().chain([(ALLOCATION_LABEL.to_owned(), owner)])))
                .send()
                .await
                .map_err(sdk(Provider::Google, "adopt the Compute Engine instance"))
                .map_err(VendorsError::mutation)?;
            receipt(id.to_owned(), &submitted, Some(instance), attempt).map(Some).map_err(VendorsError::unconfirmed)
        }
    }
}

pub(super) async fn adopted(spec: &Compute, id: &str, instance: u64, ownership: Uuid, credential: Arc<Session>) -> Result<bool, VendorsError> {
    let current = existing(spec, id, instance, &client(credential).await?).await?;
    Ok(current.labels.get(ALLOCATION_LABEL) == Some(&ownership.to_string()))
}

pub(super) async fn power(spec: &Compute, target @ (id, instance, _): (&str, u64, Uuid), running: bool, identity: Uuid, credential: Arc<Session>) -> Result<Option<GoogleReceipt>, VendorsError> {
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
            .with_idempotency(true)
            .send()
            .await
            .map(Some)
            .map_err(sdk(Provider::Google, "start the Compute Engine instance"))
            .map_err(VendorsError::mutation),
        (Some(Status::Running), false) => client
            .stop()
            .set_project(&spec.project)
            .set_zone(&spec.zone)
            .set_instance(id)
            .set_request_id(&request)
            .with_idempotency(true)
            .set_or_clear_discard_local_ssd(current.disks.iter().any(|disk| disk.r#type.as_ref() == Some(&attached_disk::Type::Scratch)).then_some(false))
            .send()
            .await
            .map(Some)
            .map_err(sdk(Provider::Google, "stop the Compute Engine instance"))
            .map_err(VendorsError::mutation),
        (state, _) => Err(sdk(Provider::Google, "change the Compute Engine instance's power state")(format!("{id} is {state:?}"))),
    }?;
    submitted.map(|operation| receipt(id.to_owned(), &operation, Some(instance), identity)).transpose().map_err(VendorsError::unconfirmed)
}

pub(super) async fn resize(spec: &Compute, target @ (id, instance, _): (&str, u64, Uuid), identity: Uuid, credential: Arc<Session>) -> Result<Option<GoogleReceipt>, VendorsError> {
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
            .with_idempotency(true)
            .set_body(InstancesSetMachineTypeRequest::new().set_machine_type(desired))
            .send()
            .await
            .map_err(sdk(Provider::Google, "resize the stopped Compute Engine instance"))
            .map_err(VendorsError::mutation)
            .and_then(|operation| receipt(id.to_owned(), &operation, Some(instance), identity).map(Some).map_err(VendorsError::unconfirmed)),
        (_, state) => Err(sdk(Provider::Google, "resize the Compute Engine instance")(format!("{id} must be stopped, found {state:?}"))),
    }
}

pub(super) async fn prepare_retirement(
    spec: &Compute,
    (id, instance, ownership): (&str, u64, Uuid),
    disposition: StorageDisposition,
    attempt: Uuid,
    credential: Arc<Session>,
) -> Result<Option<GoogleReceipt>, VendorsError> {
    let client = client(credential.clone()).await?;
    let Some(current) = describe(spec, id, &client).await? else { return Ok(None) };
    require_identity(id, instance, &current)?;
    require_owner(id, ownership, &current)?;
    let delete = disposition == StorageDisposition::Delete;
    let disks = storage::retirement_disks(spec, &current, ownership, disposition, &credential).await?;
    match disks.into_iter().find(|(_, _, auto_delete)| *auto_delete != Some(delete)) {
        None => Ok(None),
        Some((device, source, _)) => {
            let attempt = Uuid::new_v5(&attempt, device.as_bytes());
            storage::disposition(&client, spec, id, instance, (device, source), disposition, attempt).await
        }
    }
}

pub(super) async fn retire(
    spec: &Compute,
    (id, instance, ownership): (&str, u64, Uuid),
    storage: StorageDisposition,
    identity: Uuid,
    credential: Arc<Session>,
) -> Result<Option<GoogleReceipt>, VendorsError> {
    let client = client(credential.clone()).await?;
    match describe(spec, id, &client).await? {
        None => Ok(None),
        Some(current) => {
            let () = require_identity(id, instance, &current)?;
            let () = require_owner(id, ownership, &current)?;
            match current.status {
                Some(Status::Deprovisioning) => Ok(None),
                Some(Status::Terminated | Status::Stopped) => {
                    let delete = storage == StorageDisposition::Delete;
                    let prepared = storage::retirement_disks(spec, &current, ownership, storage, &credential).await?.into_iter().all(|(_, _, policy)| policy == Some(delete));
                    let () =
                        prepared.then_some(()).ok_or_else(|| sdk(Provider::Google, "retire the Compute Engine instance")(format!("{id} must be stopped with each disk configured for {storage:?}")))?;
                    client
                        .delete()
                        .set_project(&spec.project)
                        .set_zone(&spec.zone)
                        .set_instance(id)
                        .set_request_id(identity.to_string())
                        .with_idempotency(true)
                        .send()
                        .await
                        .map_err(sdk(Provider::Google, "retire the stopped Compute Engine instance"))
                        .map_err(VendorsError::mutation)
                        .and_then(|operation| receipt(id.to_owned(), &operation, Some(instance), identity).map(Some).map_err(VendorsError::unconfirmed))
                }
                state => Err(sdk(Provider::Google, "retire the Compute Engine instance")(format!("{id} must be stopped with each disk configured for {storage:?}, found {state:?}"))),
            }
        }
    }
}

pub(super) async fn retired(spec: &Compute, (id, instance, ownership): (&str, u64, Uuid), credential: Arc<Session>) -> Result<bool, VendorsError> {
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

pub(super) async fn observe(spec: &Compute, id: &str, credential: Arc<Session>) -> Result<Instance, VendorsError> {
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
        let zones = credential.zones().await?;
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
        .and_then(|machine_type| machine_type.or_else(|| google::custom_shape(&size)).ok_or_else(|| VendorsError::MissingOffering { provider, sku: size.clone(), location: zone.clone() }))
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
