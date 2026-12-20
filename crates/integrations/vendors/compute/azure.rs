use core::net::IpAddr;

use azure_core::http::headers::{ETAG, HeaderName};
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Request, StatusCode, Url};
use futures::future::{join, join_all};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;
use zirbana_document::provider::azure::{Image, Launch, VirtualMachine};

use super::{ALLOCATION_LABEL, Instance, PowerState};
use crate::account::Provider;
use crate::azure::network::{NetworkInterface, PublicIp};
use crate::azure::{AzureOperation, COMPUTE_API, DISK_API, NETWORK_API, Resource, ResourceManager, Revision, arm, compute, resource};
use crate::capacity::{Hardware, azure};
use crate::error::{VendorsError, sdk};

pub(super) mod addresses;
pub(super) mod assets;
pub(super) mod storage;

// --- [ALLOCATION] -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AzureReceipt {
    pub resource: String,
    pub operation: Option<AzureOperation>,
    pub instance: Option<String>,
    pub request: Option<String>,
}

impl AzureReceipt {
    #[must_use]
    pub fn id(&self) -> &str { &self.resource }
}

pub(super) async fn allocate(spec: &VirtualMachine, launch: &Launch, launch_context: super::LaunchContext<'_>, manager: &ResourceManager) -> Result<AzureReceipt, VendorsError> {
    let super::LaunchContext { name, identity, public_key, attachment, forwarding } = launch_context;
    let provider = Provider::Azure;
    let vm_name = allocation_name(identity);
    let url = allocation_url(spec, launch, identity)?;
    let nic = arm(&spec.subscription, &launch.network_interface, "Microsoft.Network", "networkInterfaces", NETWORK_API)?;
    let nic = manager.get::<Resource<NetworkInterface>>(nic).await?;
    let () = (nic.location.as_deref().is_some_and(|region| region.eq_ignore_ascii_case(&spec.region))
        && nic.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&launch.network_interface))
        && (!forwarding || nic.properties.as_ref().and_then(|properties| properties.enable_ip_forwarding) == Some(true))
        && attachment.is_none_or(|(_, subnet)| {
            nic.properties.as_ref().is_some_and(|properties| {
                properties.ip_configurations.iter().any(|configuration| {
                    configuration
                        .properties
                        .as_ref()
                        .and_then(|nic_properties| nic_properties.subnet.as_ref())
                        .and_then(|connected_subnet| connected_subnet.id.as_deref())
                        .is_some_and(|id| id.eq_ignore_ascii_case(subnet))
                })
            })
        }))
    .then_some(())
    .ok_or_else(|| {
        sdk(provider, "match the Azure virtual machine's network interface")(format!(
            "{} cannot supply attachment {attachment:?} or required forwarding {forwarding} in {}",
            launch.network_interface, spec.region
        ))
    })?;
    let image = match &launch.image {
        Image::Id(id) => json!({ "id": id }),
        Image::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
    };
    let mut settings = json!({
        "location": spec.region,
        "tags": { (ALLOCATION_LABEL): identity, "Name": name },
        "properties": {
            "hardwareProfile": { "vmSize": spec.size },
            "networkProfile": {
                "networkInterfaces": [{ "id": launch.network_interface, "properties": { "primary": true, "deleteOption": "Detach" } }]
            },
            "storageProfile": { "imageReference": image, "osDisk": { "name": format!("boot-{}", identity.simple()), "createOption": "FromImage", "deleteOption": "Detach" } },
            "osProfile": {
                "computerName": vm_name,
                "adminUsername": launch.user,
                "linuxConfiguration": {
                    "disablePasswordAuthentication": true,
                    "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user.as_ref()), "keyData": public_key }] }
                }
            }
        }
    });
    if let (Some(zone), Some(properties)) = (&spec.zone, settings.as_object_mut()) {
        properties.insert("zones".to_owned(), json!([zone]));
    }
    let response = manager.mutate("create the Azure virtual machine", Method::Put, &url, Some(Revision::New), Some(identity), Some(&settings)).await?;
    let instance = zirbana_document::wire::read::<Resource<compute::VirtualMachine>>(response.body().as_ref())
        .ok()
        .filter(|vm| storage::owns(&url, identity, vm))
        .and_then(|vm| vm.properties?.vm_id)
        .filter(|vm_id| !vm_id.is_empty());
    receipt(&url, &url, &response, instance, true).map_err(VendorsError::unconfirmed)
}

pub(super) async fn recover(spec: &VirtualMachine, launch: &Launch, _name: &str, identity: Uuid, manager: &ResourceManager) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = allocation_url(spec, launch, identity)?;
    manager
        .find::<Resource<compute::VirtualMachine>>(&url)
        .await?
        .map(|vm| {
            let instance = vm.properties.as_ref().and_then(|properties| properties.vm_id.clone());
            storage::owns(&url, identity, &vm)
                .then(|| AzureReceipt { instance, ..storage::observed(&url) })
                .ok_or_else(|| sdk(Provider::Azure, "recover the Azure allocation")(format!("{} does not belong to allocation {identity}", url.path())))
        })
        .transpose()
}

pub(super) async fn ready(spec: &VirtualMachine, receipt: &AzureReceipt, manager: &ResourceManager) -> Result<bool, VendorsError> {
    let url = vm_url(spec, receipt.id())?;
    match action_ready(receipt, manager).await {
        Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => match describe(&url, manager).await? {
            None => Ok(false),
            Some(vm) => {
                let allocation = receipt.id().rsplit('/').next().and_then(|name| name.strip_prefix("vm-")).and_then(|name| name.parse::<Uuid>().ok());
                let () = (allocation.is_some_and(|identity| storage::owns(&url, identity, &vm))
                    && receipt.instance.as_deref().is_none_or(|instance| storage::same_id(vm.properties.as_ref().and_then(|properties| properties.vm_id.as_deref()), Some(instance))))
                .then_some(())
                .ok_or_else(|| sdk(Provider::Azure, "observe the requested virtual machine's provisioning")(receipt.id().to_owned()))?;
                match vm.properties.and_then(|properties| properties.provisioning_state) {
                    Some(PollerStatus::Succeeded) => Ok(true),
                    Some(PollerStatus::Failed | PollerStatus::Canceled) => Err(sdk(Provider::Azure, "complete the virtual machine's provisioning")(receipt.id().to_owned())),
                    _ => Ok(false),
                }
            }
        },
        result => result,
    }
}

pub(super) async fn action_ready(receipt: &AzureReceipt, manager: &ResourceManager) -> Result<bool, VendorsError> {
    match &receipt.operation {
        Some(operation) => operation.ready(manager).await,
        None => Ok(true),
    }
}

pub(super) fn receipt(url: &Url, resource: &Url, response: &azure_core::http::RawResponse, instance: Option<String>, body_poll: bool) -> Result<AzureReceipt, VendorsError> {
    let operation = AzureOperation::from_response(url, response)?
        .filter(|operation| body_poll || url == resource || !matches!(operation, AzureOperation::Resource(_)))
        .or_else(|| body_poll.then(|| AzureOperation::Resource(resource.to_string())));
    let () = (response.status() != StatusCode::Accepted || operation.is_some())
        .then_some(())
        .ok_or_else(|| sdk(Provider::Azure, "read the Azure operation receipt")(format!("{url} accepted an operation without a polling URL")))?;
    Ok(AzureReceipt { resource: resource.path().to_owned(), operation, instance, request: response.headers().get_optional_str(&HeaderName::from_static("x-ms-request-id")).map(str::to_owned) })
}

fn allocation_name(identity: Uuid) -> String { format!("vm-{}", identity.simple()) }

fn allocation_url(spec: &VirtualMachine, launch: &Launch, identity: Uuid) -> Result<Url, VendorsError> {
    resource(&spec.subscription, &["resourceGroups", &launch.resource_group, "providers", "Microsoft.Compute", "virtualMachines", &allocation_name(identity)], COMPUTE_API)
}

pub(super) fn vm_url(spec: &VirtualMachine, id: &str) -> Result<Url, VendorsError> { arm(&spec.subscription, id, "Microsoft.Compute", "virtualMachines", COMPUTE_API) }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn adopt(spec: &VirtualMachine, id: &str, instance: &str, ownership: Uuid, attempt: Uuid, manager: &ResourceManager) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let vm = existing(spec, id, instance, &url, manager).await?;
    let ownership = ownership.to_string();
    match vm.tag(ALLOCATION_LABEL) {
        Some(held) if held == ownership => Ok(None),
        Some(held) => Err(sdk(Provider::Azure, "adopt the virtual machine")(format!("{id} already has recorded owner {held}"))),
        None => {
            let mut tags = vm.tags.unwrap_or_default();
            tags.insert(ALLOCATION_LABEL.to_owned(), ownership);
            patch(&url, instance, vm.etag.as_deref(), &json!({ "tags": tags }), attempt, manager).await.map(Some)
        }
    }
}

pub(super) async fn adopted(spec: &VirtualMachine, id: &str, instance: &str, ownership: Uuid, manager: &ResourceManager) -> Result<bool, VendorsError> {
    let vm = existing(spec, id, instance, &vm_url(spec, id)?, manager).await?;
    Ok(vm.tag(ALLOCATION_LABEL) == Some(ownership.to_string().as_str()))
}

pub(super) async fn power(
    spec: &VirtualMachine,
    target @ (id, instance, _): (&str, &str, Uuid),
    running: bool,
    identity: Uuid,
    manager: &ResourceManager,
) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let vm = owned(spec, target, &url, manager).await?;
    let state = vm.properties.as_ref().and_then(power_state);
    let action = match (state, running) {
        (Some("running" | "starting"), true) | (Some("deallocated" | "deallocating"), false) => Ok(None),
        (Some("stopped" | "deallocated"), true) => Ok(Some("start")),
        (Some("running" | "stopped"), false)
            if vm.properties.as_ref().and_then(|properties| properties.storage_profile.as_ref()).and_then(|storage| storage.os_disk.as_ref()).is_some_and(|disk| disk.diff_disk_settings.is_none()) =>
            Ok(Some("deallocate")),
        (Some("running" | "stopped"), false) => Err(sdk(Provider::Azure, "preserve the virtual machine's operating system disk")(format!("{id} has ephemeral or unreported boot storage"))),
        _ => Err(sdk(Provider::Azure, "change virtual machine power state")(format!("{id} is {state:?}"))),
    }?;
    match action {
        None => Ok(None),
        Some(action) => {
            let mut command = url.clone();
            command.path_segments_mut().map_err(|()| sdk(Provider::Azure, "address the virtual machine power operation")(url.to_string()))?.push(action);
            let response = manager.mutate("change virtual machine power state", Method::Post, &command, None, Some(identity), None::<&Value>).await?;
            receipt(&command, &url, &response, Some(instance.to_owned()), false).map(Some).map_err(VendorsError::unconfirmed)
        }
    }
}

pub(super) async fn resize(spec: &VirtualMachine, target @ (id, instance, _): (&str, &str, Uuid), attempt: Uuid, manager: &ResourceManager) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let vm = owned(spec, target, &url, manager).await?;
    let properties = vm.properties.as_ref().ok_or_else(|| sdk(Provider::Azure, "read the virtual machine's hardware and power")(id.to_owned()))?;
    let size = properties.hardware_profile.as_ref().and_then(|profile| profile.name.as_deref());
    match (size, power_state(properties)) {
        (Some(size), _) if size.eq_ignore_ascii_case(&spec.size) => Ok(None),
        (_, Some("deallocated")) => {
            let updated = json!({ "properties": { "hardwareProfile": { "vmSize": spec.size } } });
            patch(&url, instance, vm.etag.as_deref(), &updated, attempt, manager).await.map(Some)
        }
        (_, state) => Err(sdk(Provider::Azure, "resize the virtual machine")(format!("{id} must be deallocated, found {state:?}"))),
    }
}

pub(super) async fn retired(spec: &VirtualMachine, (id, instance, ownership): (&str, &str, Uuid), manager: &ResourceManager) -> Result<bool, VendorsError> {
    let url = vm_url(spec, id)?;
    match describe(&url, manager).await? {
        None => Ok(true),
        Some(vm) => {
            require_identity(spec, id, instance, &vm)?;
            require_owner(&url, ownership, &vm).map(|()| false)
        }
    }
}

async fn patch(url: &Url, instance: &str, etag: Option<&str>, update: &Value, attempt: Uuid, manager: &ResourceManager) -> Result<AzureReceipt, VendorsError> {
    let etag = etag.ok_or_else(|| sdk(Provider::Azure, "update the same virtual machine")(format!("{} has no ETag", url.path())))?;
    let response = manager.mutate("update the virtual machine", Method::Patch, url, Some(Revision::Match(etag)), Some(attempt), Some(update)).await?;
    receipt(url, url, &response, Some(instance.to_owned()), true).map_err(VendorsError::unconfirmed)
}

pub(super) async fn prepare_retirement(
    spec: &VirtualMachine,
    (id, instance, ownership): (&str, &str, Uuid),
    storage: StorageDisposition,
    attempt: Uuid,
    manager: &ResourceManager,
) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let response = match manager.send(Request::new(url.clone(), Method::Get)).await {
        Err(error) if error.http_status() == Some(StatusCode::NotFound) => return Ok(None),
        response => response.map_err(sdk(Provider::Azure, "load disk settings for the virtual machine"))?,
    };
    let mut body: Value = zirbana_document::wire::read(response.body().as_ref()).map_err(sdk(Provider::Azure, "read disk settings for the virtual machine"))?;
    let vm = Resource::<compute::VirtualMachine>::deserialize(&body).map_err(sdk(Provider::Azure, "decode the virtual machine's disk settings"))?;
    require_identity(spec, id, instance, &vm)?;
    require_owner(&url, ownership, &vm)?;
    let properties = vm.properties.as_ref().ok_or_else(|| sdk(Provider::Azure, "observe the virtual machine before retirement")(id.to_owned()))?;
    retirement_storage(spec, manager, id, ownership, storage, properties).await?;
    let wanted = disk_policy(storage);
    let disks = properties.storage_profile.as_ref().ok_or_else(|| sdk(Provider::Azure, "observe the virtual machine's disks")(id.to_owned()))?;
    let boot = disks.os_disk.as_ref().ok_or_else(|| sdk(Provider::Azure, "observe the virtual machine's boot disk")(id.to_owned()))?;
    if boot.delete_option.as_deref() == Some(wanted) && disks.data_disks.iter().all(|disk| disk.delete_option.as_deref() == Some(wanted)) {
        return Ok(None);
    }
    let revision = vm.etag.as_deref().or_else(|| response.headers().get_optional_str(&ETAG));
    let mut disk_settings = body.pointer_mut("/properties/storageProfile").map(Value::take).ok_or_else(|| sdk(Provider::Azure, "read the virtual machine's storage profile")(id.to_owned()))?;
    let malformed = || sdk(Provider::Azure, "read disk retirement settings")(id.to_owned());
    let edit = |disk: &mut Value| disk.as_object_mut().ok_or_else(malformed).map(|settings| drop(settings.insert("deleteOption".to_owned(), json!(wanted))));
    edit(disk_settings.get_mut("osDisk").ok_or_else(malformed)?)?;
    if let Some(data) = disk_settings.get_mut("dataDisks").and_then(Value::as_array_mut) {
        data.iter_mut().try_for_each(edit)?;
    }
    patch(&url, instance, revision, &json!({ "properties": { "storageProfile": disk_settings } }), attempt, manager).await.map(Some)
}

const fn disk_policy(disposition: StorageDisposition) -> &'static str {
    match disposition {
        StorageDisposition::Retain => "Detach",
        StorageDisposition::Delete => "Delete",
    }
}

async fn retirement_storage(
    spec: &VirtualMachine,
    manager: &ResourceManager,
    vm: &str,
    owner: Uuid,
    disposition: StorageDisposition,
    properties: &compute::VirtualMachine,
) -> Result<(), VendorsError> {
    let error = sdk(Provider::Azure, "identify the virtual machine disks affected by retirement");
    let disks = properties.storage_profile.as_ref().ok_or_else(|| error(format!("{vm} omitted its storage profile")))?;
    let boot = disks.os_disk.as_ref().filter(|disk| disk.diff_disk_settings.is_none()).ok_or_else(|| error(format!("{vm} has ephemeral or unreported boot storage")))?;
    let boot = boot.managed_disk.as_ref().and_then(|disk| disk.id.as_deref()).ok_or_else(|| error(format!("{vm} did not identify its managed boot disk")))?;
    if disposition == StorageDisposition::Delete {
        let generated_boot = format!("boot-{}", owner.simple());
        let ids = core::iter::once(Some(boot)).chain(disks.data_disks.iter().map(|disk| disk.managed_disk.as_ref().and_then(|reference| reference.id.as_deref())));
        join_all(ids.map(async |id| {
            let id = id.ok_or_else(|| error(format!("{vm} has an attachment without a reported managed disk ID")))?;
            let url = arm(&spec.subscription, id, "Microsoft.Compute", "disks", DISK_API)?;
            let found: Resource<compute::Volume> = manager.get(url).await?;
            let created_boot = id.eq_ignore_ascii_case(boot)
                && id.rsplit('/').next().is_some_and(|name| name.eq_ignore_ascii_case(&generated_boot))
                && vm.rsplit('/').next().is_some_and(|name| name.strip_prefix("vm-").and_then(|allocation| allocation.parse::<Uuid>().ok()) == Some(owner));
            let tagged = found.tag(ALLOCATION_LABEL) == Some(owner.to_string().as_str());
            (storage::same_id(found.id.as_deref(), Some(id))
                && storage::same_id(found.managed_by.as_deref(), Some(vm))
                && found.managed_by_extended.iter().all(|attached| attached.eq_ignore_ascii_case(vm))
                && found.properties.as_ref().is_some_and(|disk| disk.unique_id.is_some())
                && (tagged || created_boot))
                .then_some(())
                .ok_or_else(|| error(format!("{id} is missing, shared, or belongs to a different allocation")))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(())
}

pub(super) async fn retire(
    spec: &VirtualMachine,
    (id, instance, ownership): (&str, &str, Uuid),
    storage: StorageDisposition,
    identity: Uuid,
    manager: &ResourceManager,
) -> Result<Option<AzureReceipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    match describe(&url, manager).await? {
        None => Ok(None),
        Some(vm) => {
            let () = require_identity(spec, id, instance, &vm)?;
            let () = require_owner(&url, ownership, &vm)?;
            let properties = vm.properties.as_ref().ok_or_else(|| sdk(Provider::Azure, "read the virtual machine's storage and power")(id.to_owned()))?;
            retirement_storage(spec, manager, id, ownership, storage, properties).await?;
            let wanted = disk_policy(storage);
            let storage_agrees = properties.storage_profile.as_ref().is_some_and(|profile| {
                profile.os_disk.as_ref().is_some_and(|os| os.diff_disk_settings.is_none() && os.delete_option.as_deref() == Some(wanted))
                    && profile.data_disks.iter().all(|disk| disk.delete_option.as_deref() == Some(wanted))
            });
            let preserves_network = properties
                .network_profile
                .as_ref()
                .is_some_and(|profile| profile.network_interfaces.iter().all(|nic| nic.properties.as_ref().and_then(|nic_properties| nic_properties.delete_option.as_deref()) == Some("Detach")));
            let () = (power_state(properties) == Some("deallocated") && storage_agrees && preserves_network).then_some(()).ok_or_else(|| {
                sdk(Provider::Azure, "retire the virtual machine")(format!("{id} must be deallocated with its disks configured for {storage:?} and its network interfaces detached on deletion"))
            })?;
            let response = manager.mutate("retire the deallocated virtual machine", Method::Delete, &url, vm.etag.as_deref().map(Revision::Match), Some(identity), None::<&Value>).await?;
            receipt(&url, &url, &response, Some(instance.to_owned()), false).map(Some).map_err(VendorsError::unconfirmed)
        }
    }
}

fn power_state(properties: &compute::VirtualMachine) -> Option<&str> {
    properties.instance_view.as_ref()?.statuses.iter().filter_map(|status| status.code.as_deref()?.strip_prefix("PowerState/")).unique().exactly_one().ok()
}

pub(super) async fn existing(spec: &VirtualMachine, id: &str, instance: &str, url: &Url, manager: &ResourceManager) -> Result<Resource<compute::VirtualMachine>, VendorsError> {
    let vm = describe(url, manager).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Azure, id: id.to_owned() })?;
    let () = require_identity(spec, id, instance, &vm)?;
    Ok(vm)
}

async fn owned(spec: &VirtualMachine, (id, instance, ownership): (&str, &str, Uuid), url: &Url, manager: &ResourceManager) -> Result<Resource<compute::VirtualMachine>, VendorsError> {
    let vm = existing(spec, id, instance, url, manager).await?;
    require_owner(url, ownership, &vm)?;
    Ok(vm)
}

pub(super) async fn identified(spec: &VirtualMachine, machine: super::lifecycle::OwnedInstance<'_>, url: &Url, manager: &ResourceManager) -> Result<Resource<compute::VirtualMachine>, VendorsError> {
    match machine.allocation {
        Some(owner) => owned(spec, (machine.id, machine.immutable_id, owner), url, manager).await,
        None => existing(spec, machine.id, machine.immutable_id, url, manager).await,
    }
}

fn require_owner(url: &Url, ownership: Uuid, vm: &Resource<compute::VirtualMachine>) -> Result<(), VendorsError> {
    storage::owns(url, ownership, vm).then_some(()).ok_or_else(|| sdk(Provider::Azure, "observe virtual machine ownership")(format!("{} does not belong to {ownership}", url.path())))
}

async fn describe(url: &Url, manager: &ResourceManager) -> Result<Option<Resource<compute::VirtualMachine>>, VendorsError> {
    let mut expanded = url.clone();
    expanded.query_pairs_mut().append_pair("$expand", "instanceView");
    let response = match manager.send(Request::new(expanded, Method::Get)).await {
        Err(error) if error.http_status() == Some(StatusCode::NotFound) => return Ok(None),
        response => response.map_err(sdk(Provider::Azure, "observe the virtual machine"))?,
    };
    let mut vm: Resource<compute::VirtualMachine> = zirbana_document::wire::read(response.body().as_ref()).map_err(sdk(Provider::Azure, "decode the virtual machine"))?;
    vm.etag = vm.etag.or_else(|| response.headers().get_optional_str(&ETAG).map(str::to_owned));
    Ok(Some(vm))
}

fn require_identity(spec: &VirtualMachine, id: &str, instance: &str, vm: &Resource<compute::VirtualMachine>) -> Result<(), VendorsError> {
    let actual = vm.properties.as_ref().and_then(|properties| properties.vm_id.as_deref());
    (actual.is_some_and(|actual| actual.eq_ignore_ascii_case(instance))
        && vm.id.as_deref().is_some_and(|resource| resource.eq_ignore_ascii_case(id))
        && vm.location.as_deref().is_some_and(|region| region.eq_ignore_ascii_case(&spec.region))
        && spec.zone.as_ref().is_none_or(|zone| vm.zones.contains(zone)))
    .then_some(())
    .ok_or_else(|| {
        sdk(Provider::Azure, "identify the virtual machine")(format!(
            "{id} reported VM ID {actual:?} in {:?} and zones {:?}, expected {instance} in {} and zone {:?}",
            vm.location, vm.zones, spec.region, spec.zone
        ))
    })
}

async fn related<T>(operation: &'static str, requests: impl IntoIterator<Item = impl Future<Output = Result<T, VendorsError>>>) -> Result<Vec<T>, VendorsError> {
    let (values, mut failures): (Vec<_>, Vec<_>) = join_all(requests).await.into_iter().partition_result();
    match failures.pop() {
        None => Ok(values),
        Some(error) if failures.is_empty() => Err(error),
        Some(last) => Err(sdk(Provider::Azure, operation)(failures.into_iter().chain([last]).format("; ").to_string())),
    }
}

pub(super) async fn observe(spec: &VirtualMachine, id: &str, manager: &ResourceManager) -> Result<Instance, VendorsError> {
    let arm = |identifier: &str, namespace: &str, kind: &str, version: &str| arm(&spec.subscription, identifier, namespace, kind, version);
    let missing = |field| sdk(Provider::Azure, "read the virtual machine")(format!("{id} did not report {field}"));
    let vm = describe(&vm_url(spec, id)?, manager).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Azure, id: id.to_owned() })?;
    let () = vm.id.as_deref().filter(|held| held.eq_ignore_ascii_case(id)).map(|_| ()).ok_or_else(|| missing("the requested resource ID"))?;
    let machine = vm.properties.ok_or_else(|| missing("its properties"))?;
    let state = power_state(&machine).filter(|state| !state.is_empty()).ok_or_else(|| missing("a single power state"))?.to_owned();
    let immutable_id = machine.vm_id.filter(|identifier| !identifier.is_empty()).ok_or_else(|| missing("its immutable VM ID"))?;
    let profile = machine.hardware_profile.ok_or_else(|| missing("its hardware profile"))?;
    let size = profile.name.filter(|size| !size.is_empty()).ok_or_else(|| missing("its VM size"))?;
    let interfaces = machine
        .network_profile
        .into_iter()
        .flat_map(|network| network.network_interfaces)
        .sorted_by_key(|reference| reference.properties.as_ref().is_none_or(|properties| properties.primary != Some(true)))
        .map(|reference| reference.id.ok_or_else(|| missing("an attached network interface's resource ID")))
        .collect::<Result<Vec<_>, _>>()?;
    let interfaces = related(
        "read attached virtual machine network interfaces",
        interfaces.into_iter().unique_by(|identifier| identifier.to_ascii_lowercase()).map(async |identifier| manager.get::<Resource<NetworkInterface>>(arm(&identifier, "Microsoft.Network", "networkInterfaces", NETWORK_API)?).await),
    );
    let region = vm.location.ok_or_else(|| missing("its region"))?;
    let zone = vm.zones.into_iter().next();
    let (interfaces, sku) = join(interfaces, azure::sku(manager, &spec.subscription, &region, &size)).await;
    let hardware = sku.as_ref().map_or_else(Hardware::unread, |offering| azure::hardware(offering, &region, zone.as_deref()).0);
    let vcpus = match profile.details.and_then(|details| details.vcpus_available) {
        Some(count) => (count != 0).then_some(count),
        None => hardware.vcpus,
    };
    let configurations = interfaces?
        .into_iter()
        .filter_map(|interface| interface.properties)
        .flat_map(|properties| properties.ip_configurations.into_iter().filter_map(|configuration| configuration.properties).sorted_by_key(|configuration| configuration.primary != Some(true)))
        .collect::<Vec<_>>();
    let parse = |address: &str| address.parse::<IpAddr>().map_err(sdk(Provider::Azure, "read an assigned IP address"));
    let private =
        configurations.iter().filter_map(|configuration| configuration.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(parse).collect::<Result<Vec<_>, _>>()?;
    let public = configurations
        .into_iter()
        .filter_map(|configuration| configuration.public_ip_address)
        .map(|address| address.id.ok_or_else(|| missing("an attached public IP address's resource ID")))
        .collect::<Result<Vec<_>, _>>()?;
    let public = related(
        "read virtual machine public IP resources",
        public.into_iter().unique_by(|identifier| identifier.to_ascii_lowercase()).map(async |identifier| {
            let address: Resource<PublicIp> = manager.get(arm(&identifier, "Microsoft.Network", "publicIPAddresses", NETWORK_API)?).await?;
            address.properties.and_then(|properties| properties.ip_address).as_deref().map(parse).transpose()
        }),
    )
    .await?
    .into_iter()
    .flatten()
    .unique()
    .collect();
    let power = match state.as_str() {
        "running" => PowerState::Running,
        "stopped" => PowerState::Stopped,
        "deallocated" => PowerState::Deallocated,
        "starting" | "stopping" | "deallocating" => PowerState::Transitioning,
        _ => PowerState::Unknown,
    };
    Ok(Instance { id: immutable_id, state, power, region, zone, size, hardware: Hardware { vcpus, ..hardware }, public, private })
}
