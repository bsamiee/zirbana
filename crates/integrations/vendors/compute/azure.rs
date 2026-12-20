use core::net::IpAddr;

use azure_core::http::headers::{CONTENT_TYPE, HeaderName, IF_MATCH};
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Request, StatusCode, Url};
use azure_mgmt_compute::models::{
    CreateOption, DeleteOption, HardwareProfile, ImageReference, LinuxConfiguration, NetworkInterfaceReference, NetworkInterfaceReferenceProperties, NetworkProfile, OsDisk, OsProfile, Resource,
    SshConfiguration, SshPublicKey, StorageProfile, SubResource, UpdateResource, VirtualMachine, VirtualMachineProperties, VirtualMachineUpdate, hardware_profile,
    network_interface_reference_properties,
};
use azure_mgmt_network::models::{NetworkInterface, PublicIpAddress};
use futures::future::{join, join_all};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;
use zirbana_document::provider::azure::{Image, Launch};

use self::storage::owns;
use super::{ALLOCATION_LABEL, AllocationError, Instance, PowerState};
use crate::azure::{Operation, ResourceManager, resource};
use crate::capacity::{Hardware, azure};
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

pub mod addresses;
pub mod storage;

pub(super) const COMPUTE_API: &str = "2026-04-01";
pub(super) const NETWORK_API: &str = "2026-03-01";

// --- [ALLOCATION] -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub resource: String,
    pub operation: Option<Operation>,
    pub instance: Option<String>,
    pub request: Option<String>,
}

impl Receipt {
    #[must_use]
    pub fn id(&self) -> &str { &self.resource }
}

pub async fn allocate(
    spec: &zirbana_document::provider::azure::VirtualMachine,
    launch: &Launch,
    name: &str,
    identity: Uuid,
    public_key: &str,
    attachment: Option<(&str, &str)>,
    forwarding: bool,
    manager: &ResourceManager,
) -> Result<Receipt, AllocationError> {
    let provider = Provider::Azure;
    let url = allocation_url(spec, launch, identity).map_err(AllocationError::Rejected)?;
    let nic = arm(&spec.subscription, &launch.network_interface, "Microsoft.Network", "networkInterfaces", NETWORK_API).map_err(AllocationError::Rejected)?;
    let nic = manager.get::<NetworkInterface>(nic).await.map_err(AllocationError::Rejected)?;
    let () = (nic.resource.location.as_deref().is_some_and(|region| region.eq_ignore_ascii_case(&spec.region))
        && nic.resource.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&launch.network_interface))
        && (!forwarding || nic.properties.as_ref().and_then(|properties| properties.enable_ip_forwarding) == Some(true))
        && attachment.is_none_or(|(_, subnet)| {
            nic.properties.as_ref().is_some_and(|properties| {
                properties.ip_configurations.iter().any(|configuration| {
                    configuration
                        .properties
                        .as_ref()
                        .and_then(|properties| properties.subnet.as_ref())
                        .and_then(|subnet| subnet.sub_resource.id.as_deref())
                        .is_some_and(|id| id.eq_ignore_ascii_case(subnet))
                })
            })
        }))
    .then_some(())
    .ok_or_else(|| {
        AllocationError::Rejected(sdk(provider, "match the Azure virtual machine's network interface")(format!(
            "{} cannot supply attachment {attachment:?} or required forwarding {forwarding} in {}",
            launch.network_interface, spec.region
        )))
    })?;
    let image_reference = match &launch.image {
        Image::Id(id) => ImageReference { sub_resource: SubResource { id: Some(id.clone()) }, ..ImageReference::new() },
        Image::Marketplace { publisher, offer, sku, version } =>
            ImageReference { publisher: Some(publisher.clone()), offer: Some(offer.clone()), sku: Some(sku.clone()), version: Some(version.clone()), ..ImageReference::new() },
    };
    let storage =
        StorageProfile { image_reference: Some(image_reference), os_disk: Some(OsDisk { delete_option: Some(DeleteOption::Detach), ..OsDisk::new(CreateOption::FromImage) }), ..StorageProfile::new() };
    let network = NetworkProfile {
        network_interfaces: vec![NetworkInterfaceReference {
            sub_resource: SubResource { id: Some(launch.network_interface.clone()) },
            properties: Some(NetworkInterfaceReferenceProperties { primary: Some(true), delete_option: Some(network_interface_reference_properties::DeleteOption::Detach) }),
        }],
        ..NetworkProfile::new()
    };
    let os = OsProfile {
        admin_username: Some(launch.user.as_ref().to_owned()),
        linux_configuration: Some(LinuxConfiguration {
            disable_password_authentication: Some(true),
            ssh: Some(SshConfiguration { public_keys: vec![SshPublicKey { path: Some(format!("/home/{}/.ssh/authorized_keys", launch.user.as_ref())), key_data: Some(public_key.to_owned()) }] }),
            ..LinuxConfiguration::new()
        }),
        ..OsProfile::new()
    };
    let specification = VirtualMachine {
        properties: Some(VirtualMachineProperties {
            hardware_profile: Some(hardware(&spec.size)),
            network_profile: Some(network),
            storage_profile: Some(storage),
            os_profile: Some(os),
            ..VirtualMachineProperties::new()
        }),
        zones: spec.zone.clone().into_iter().collect(),
        ..VirtualMachine::new(Resource { tags: Some(serde_json::json!({(ALLOCATION_LABEL): identity.to_string(), "Name": name})), ..Resource::new(spec.region.clone()) })
    };
    let mut request = Request::new(url.clone(), Method::Put);
    request.insert_header(CONTENT_TYPE, "application/json");
    request.insert_header(HeaderName::from_static("if-none-match"), "*");
    request.insert_header(HeaderName::from_static("x-ms-client-request-id"), identity.to_string());
    request.set_body(serde_json::to_vec(&specification).map_err(sdk(provider, "encode the Azure virtual machine")).map_err(AllocationError::Rejected)?);
    let response = manager.send(request).await.map_err(|error| {
        let status = error.http_status();
        let error = sdk(provider, "create the Azure virtual machine")(error);
        match status {
            Some(StatusCode::BadRequest | StatusCode::Unauthorized | StatusCode::Forbidden | StatusCode::NotFound | StatusCode::UnprocessableEntity) => AllocationError::Rejected(error),
            _ => AllocationError::Unconfirmed(error),
        }
    })?;
    receipt(&url, &url, &response, None, true).map_err(AllocationError::Unconfirmed)
}

pub async fn recover(spec: &zirbana_document::provider::azure::VirtualMachine, launch: &Launch, _name: &str, identity: Uuid, manager: &ResourceManager) -> Result<Option<Receipt>, VendorsError> {
    let url = allocation_url(spec, launch, identity)?;
    manager
        .find::<VirtualMachine>(&url)
        .await?
        .map(|vm| {
            let instance = vm.properties.and_then(|properties| properties.vm_id);
            owns(&url, identity, vm.resource.id.as_deref(), vm.resource.tags.as_ref())
                .then(|| Receipt { instance, ..storage::observed(&url) })
                .ok_or_else(|| sdk(Provider::Azure, "recover the Azure allocation")(format!("{} does not belong to allocation {identity}", url.path())))
        })
        .transpose()
}

pub async fn ready(spec: &zirbana_document::provider::azure::VirtualMachine, receipt: &Receipt, manager: &ResourceManager) -> Result<bool, VendorsError> {
    let url = vm_url(spec, receipt.id())?;
    match action_ready(receipt, manager).await {
        Err(VendorsError::Sdk { ref source, .. }) if source.downcast_ref::<azure_core::Error>().and_then(azure_core::Error::http_status) == Some(StatusCode::NotFound) => {
            match describe(&url, manager).await? {
                None => Ok(false),
                Some(vm) => {
                    let allocation = receipt.id().rsplit('/').next().and_then(|name| name.strip_prefix("vm-")).and_then(|name| name.parse::<Uuid>().ok());
                    let () = (allocation.is_some_and(|identity| owns(&url, identity, vm.resource.id.as_deref(), vm.resource.tags.as_ref()))
                        && receipt.instance.as_ref().is_none_or(|instance| vm.properties.as_ref().and_then(|properties| properties.vm_id.as_ref()) == Some(instance)))
                    .then_some(())
                    .ok_or_else(|| sdk(Provider::Azure, "observe the requested virtual machine's provisioning")(receipt.id().to_owned()))?;
                    match vm.properties.and_then(|properties| properties.provisioning_state).as_deref().map(PollerStatus::from) {
                        Some(PollerStatus::Succeeded) => Ok(true),
                        Some(PollerStatus::Failed | PollerStatus::Canceled) => Err(sdk(Provider::Azure, "complete the virtual machine's provisioning")(receipt.id().to_owned())),
                        _ => Ok(false),
                    }
                }
            }
        }
        result => result,
    }
}

pub async fn action_ready(receipt: &Receipt, manager: &ResourceManager) -> Result<bool, VendorsError> {
    match &receipt.operation {
        Some(operation) => operation.ready(manager).await,
        None => Ok(true),
    }
}

fn receipt(url: &Url, resource: &Url, response: &azure_core::http::RawResponse, instance: Option<String>, body_poll: bool) -> Result<Receipt, VendorsError> {
    let operation = Operation::from_response(url, response)?.or_else(|| body_poll.then(|| Operation::Resource(resource.to_string())));
    let () = (response.status() != StatusCode::Accepted || operation.is_some())
        .then_some(())
        .ok_or_else(|| sdk(Provider::Azure, "read the Azure operation receipt")(format!("{url} accepted an operation without a polling URL")))?;
    Ok(Receipt { resource: resource.path().to_owned(), operation, instance, request: response.headers().get_optional_str(&HeaderName::from_static("x-ms-request-id")).map(str::to_owned) })
}

fn allocation_url(spec: &zirbana_document::provider::azure::VirtualMachine, launch: &Launch, identity: Uuid) -> Result<Url, VendorsError> {
    resource(&spec.subscription, &["resourceGroups", &launch.resource_group, "providers", "Microsoft.Compute", "virtualMachines", &format!("vm-{}", identity.simple())], COMPUTE_API)
}

pub(super) fn vm_url(spec: &zirbana_document::provider::azure::VirtualMachine, id: &str) -> Result<Url, VendorsError> { arm(&spec.subscription, id, "Microsoft.Compute", "virtualMachines", COMPUTE_API) }

fn hardware(size: &str) -> HardwareProfile { HardwareProfile { vm_size: Some(size.parse().unwrap_or_else(|_| hardware_profile::VmSize::UnknownValue(size.to_owned()))), ..HardwareProfile::new() } }

pub(super) fn arm(subscription: &str, identifier: &str, namespace: &str, kind: &str, version: &str) -> Result<Url, VendorsError> {
    let parts = identifier.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["", subscriptions, actual_subscription, groups, group, providers, actual_namespace, actual_kind, name]
            if subscriptions.eq_ignore_ascii_case("subscriptions")
                && groups.eq_ignore_ascii_case("resourceGroups")
                && providers.eq_ignore_ascii_case("providers")
                && actual_subscription.eq_ignore_ascii_case(subscription)
                && actual_namespace.eq_ignore_ascii_case(namespace)
                && actual_kind.eq_ignore_ascii_case(kind)
                && !matches!(*group, "" | "." | "..")
                && !matches!(*name, "" | "." | "..") =>
            resource(actual_subscription, &[groups, group, providers, actual_namespace, actual_kind, name], version),
        _ => Err(sdk(Provider::Azure, "resolve the ARM resource ID")(format!("{identifier} does not identify a {namespace}/{kind} resource in subscription {subscription}"))),
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn adopt(spec: &zirbana_document::provider::azure::VirtualMachine, id: &str, instance: &str, ownership: Uuid, manager: &ResourceManager) -> Result<Option<Receipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let vm = existing(spec, id, instance, &url, manager).await?;
    let tags = match vm.resource.tags {
        Some(Value::Object(tags)) => Ok(tags),
        Some(_) => Err(sdk(Provider::Azure, "read the virtual machine tags")(format!("{id} returned non-object tags"))),
        None => Ok(serde_json::Map::new()),
    }?;
    let ownership = ownership.to_string();
    match owner(&tags) {
        Some(Value::String(label)) if label == &ownership => Ok(None),
        Some(label) => Err(sdk(Provider::Azure, "adopt the virtual machine")(format!("{id} already has recorded owner {label}"))),
        None => {
            let tags = tags.into_iter().chain([(ALLOCATION_LABEL.to_owned(), Value::String(ownership))]).collect();
            let update = VirtualMachineUpdate { update_resource: UpdateResource { tags: Some(Value::Object(tags)) }, ..VirtualMachineUpdate::new() };
            patch(&url, instance, vm.etag.as_deref(), &update, manager).await.map(Some)
        }
    }
}

pub async fn adopted(spec: &zirbana_document::provider::azure::VirtualMachine, id: &str, instance: &str, ownership: Uuid, manager: &ResourceManager) -> Result<bool, VendorsError> {
    let vm = existing(spec, id, instance, &vm_url(spec, id)?, manager).await?;
    Ok(vm.resource.tags.as_ref().and_then(Value::as_object).and_then(owner).and_then(Value::as_str) == Some(ownership.to_string().as_str()))
}

fn owner(tags: &serde_json::Map<String, Value>) -> Option<&Value> { tags.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(ALLOCATION_LABEL).then_some(value)) }

pub async fn power(
    spec: &zirbana_document::provider::azure::VirtualMachine,
    target @ (id, instance, _): (&str, &str, Uuid),
    running: bool,
    identity: Uuid,
    manager: &ResourceManager,
) -> Result<Option<Receipt>, VendorsError> {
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
            let mut request = Request::new(command.clone(), Method::Post);
            request.insert_header(HeaderName::from_static("x-ms-client-request-id"), identity.to_string());
            let response = manager.send(request).await.map_err(sdk(Provider::Azure, "change virtual machine power state"))?;
            receipt(&command, &url, &response, Some(instance.to_owned()), false).map(Some)
        }
    }
}

pub async fn resize(spec: &zirbana_document::provider::azure::VirtualMachine, target @ (id, instance, _): (&str, &str, Uuid), manager: &ResourceManager) -> Result<Option<Receipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    let vm = owned(spec, target, &url, manager).await?;
    let properties = vm.properties.as_ref().ok_or_else(|| sdk(Provider::Azure, "read the virtual machine's hardware and power")(id.to_owned()))?;
    let size =
        properties.hardware_profile.as_ref().and_then(|profile| profile.vm_size.as_ref()).map(serde_json::to_value).transpose().map_err(sdk(Provider::Azure, "read the virtual machine size"))?;
    match (size.as_ref().and_then(Value::as_str), power_state(properties)) {
        (Some(size), _) if size.eq_ignore_ascii_case(&spec.size) => Ok(None),
        (_, Some("deallocated")) => {
            let updated =
                VirtualMachineUpdate { properties: Some(VirtualMachineProperties { hardware_profile: Some(hardware(&spec.size)), ..VirtualMachineProperties::new() }), ..VirtualMachineUpdate::new() };
            patch(&url, instance, vm.etag.as_deref(), &updated, manager).await.map(Some)
        }
        (_, state) => Err(sdk(Provider::Azure, "resize the virtual machine")(format!("{id} must be deallocated, found {state:?}"))),
    }
}

pub async fn retired(spec: &zirbana_document::provider::azure::VirtualMachine, (id, instance, ownership): (&str, &str, Uuid), manager: &ResourceManager) -> Result<bool, VendorsError> {
    let url = vm_url(spec, id)?;
    match describe(&url, manager).await? {
        None => Ok(true),
        Some(vm) => {
            require_identity(spec, id, instance, &vm)?;
            require_owner(&url, ownership, &vm).map(|()| false)
        }
    }
}

async fn patch(url: &Url, instance: &str, etag: Option<&str>, update: &VirtualMachineUpdate, manager: &ResourceManager) -> Result<Receipt, VendorsError> {
    let etag = etag.ok_or_else(|| sdk(Provider::Azure, "update the same virtual machine")(format!("{} has no ETag", url.path())))?;
    let mut request = Request::new(url.clone(), Method::Patch);
    request.insert_header(CONTENT_TYPE, "application/json");
    request.insert_header(IF_MATCH, etag.to_owned());
    request.set_body(serde_json::to_vec(update).map_err(sdk(Provider::Azure, "encode the virtual machine update"))?);
    let response = manager.send(request).await.map_err(sdk(Provider::Azure, "update the virtual machine"))?;
    receipt(url, url, &response, Some(instance.to_owned()), true)
}

pub async fn retire(
    spec: &zirbana_document::provider::azure::VirtualMachine,
    (id, instance, ownership): (&str, &str, Uuid),
    storage: StorageDisposition,
    identity: Uuid,
    manager: &ResourceManager,
) -> Result<Option<Receipt>, VendorsError> {
    let url = vm_url(spec, id)?;
    match describe(&url, manager).await? {
        None => Ok(None),
        Some(vm) => {
            let () = require_identity(spec, id, instance, &vm)?;
            let () = require_owner(&url, ownership, &vm)?;
            let properties = vm.properties.as_ref().ok_or_else(|| sdk(Provider::Azure, "read the virtual machine's storage and power")(id.to_owned()))?;
            let wanted = match storage {
                StorageDisposition::Retain => DeleteOption::Detach,
                StorageDisposition::Delete => DeleteOption::Delete,
            };
            let storage_agrees = properties.storage_profile.as_ref().is_some_and(|profile| {
                profile.os_disk.as_ref().is_some_and(|os| os.diff_disk_settings.is_none() && os.delete_option.as_ref() == Some(&wanted))
                    && profile.data_disks.iter().all(|disk| disk.delete_option.as_ref() == Some(&wanted))
            });
            let preserves_network = properties.network_profile.as_ref().is_some_and(|profile| {
                profile
                    .network_interfaces
                    .iter()
                    .all(|nic| nic.properties.as_ref().and_then(|properties| properties.delete_option.as_ref()) == Some(&network_interface_reference_properties::DeleteOption::Detach))
            });
            let () = (power_state(properties) == Some("deallocated") && storage_agrees && preserves_network).then_some(()).ok_or_else(|| {
                sdk(Provider::Azure, "retire the virtual machine")(format!("{id} must be deallocated with its disks configured for {storage:?} and its network interfaces detached on deletion"))
            })?;
            let mut request = Request::new(url.clone(), Method::Delete);
            request.insert_header(HeaderName::from_static("x-ms-client-request-id"), identity.to_string());
            let response = manager.send(request).await.map_err(sdk(Provider::Azure, "retire the deallocated virtual machine"))?;
            receipt(&url, &url, &response, Some(instance.to_owned()), false).map(Some)
        }
    }
}

fn power_state(properties: &VirtualMachineProperties) -> Option<&str> {
    properties.instance_view.as_ref()?.statuses.iter().filter_map(|status| status.code.as_deref()?.strip_prefix("PowerState/")).unique().exactly_one().ok()
}

pub(super) async fn existing(spec: &zirbana_document::provider::azure::VirtualMachine, id: &str, instance: &str, url: &Url, manager: &ResourceManager) -> Result<VirtualMachine, VendorsError> {
    let vm = describe(url, manager).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Azure, id: id.to_owned() })?;
    let () = require_identity(spec, id, instance, &vm)?;
    Ok(vm)
}

async fn owned(spec: &zirbana_document::provider::azure::VirtualMachine, (id, instance, ownership): (&str, &str, Uuid), url: &Url, manager: &ResourceManager) -> Result<VirtualMachine, VendorsError> {
    let vm = existing(spec, id, instance, url, manager).await?;
    require_owner(url, ownership, &vm)?;
    Ok(vm)
}

fn require_owner(url: &Url, ownership: Uuid, vm: &VirtualMachine) -> Result<(), VendorsError> {
    owns(url, ownership, vm.resource.id.as_deref(), vm.resource.tags.as_ref())
        .then_some(())
        .ok_or_else(|| sdk(Provider::Azure, "observe virtual machine ownership")(format!("{} does not belong to {ownership}", url.path())))
}

async fn describe(url: &Url, manager: &ResourceManager) -> Result<Option<VirtualMachine>, VendorsError> {
    let mut expanded = url.clone();
    expanded.query_pairs_mut().append_pair("$expand", "instanceView");
    manager.find(&expanded).await
}

fn require_identity(spec: &zirbana_document::provider::azure::VirtualMachine, id: &str, instance: &str, vm: &VirtualMachine) -> Result<(), VendorsError> {
    let actual = vm.properties.as_ref().and_then(|properties| properties.vm_id.as_deref());
    (actual.is_some_and(|actual| actual.eq_ignore_ascii_case(instance))
        && vm.resource.id.as_deref().is_some_and(|resource| resource.eq_ignore_ascii_case(id))
        && vm.resource.location.eq_ignore_ascii_case(&spec.region)
        && spec.zone.as_ref().is_none_or(|zone| vm.zones.contains(zone)))
    .then_some(())
    .ok_or_else(|| {
        sdk(Provider::Azure, "identify the virtual machine")(format!(
            "{id} reported VM ID {actual:?} in {} and zones {:?}, expected {instance} in {} and zone {:?}",
            vm.resource.location, vm.zones, spec.region, spec.zone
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

pub(super) async fn observe(spec: &zirbana_document::provider::azure::VirtualMachine, id: &str, manager: &ResourceManager) -> Result<Instance, VendorsError> {
    let arm = |identifier: &str, namespace: &str, kind: &str, version: &str| arm(&spec.subscription, identifier, namespace, kind, version);
    let missing = |field| sdk(Provider::Azure, "read the virtual machine")(format!("{id} did not report {field}"));
    let vm = describe(&vm_url(spec, id)?, manager).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Azure, id: id.to_owned() })?;
    let () = vm.resource.id.as_deref().filter(|held| held.eq_ignore_ascii_case(id)).map(|_| ()).ok_or_else(|| missing("the requested resource ID"))?;
    let machine = vm.properties.ok_or_else(|| missing("its properties"))?;
    let state = power_state(&machine).filter(|state| !state.is_empty()).ok_or_else(|| missing("a single power state"))?.to_owned();
    let immutable_id = machine.vm_id.filter(|identifier| !identifier.is_empty()).ok_or_else(|| missing("its immutable VM ID"))?;
    let profile = machine.hardware_profile.ok_or_else(|| missing("its hardware profile"))?;
    let size = profile.vm_size.ok_or_else(|| missing("its VM size"))?;
    let size = match serde_json::to_value(size).map_err(sdk(Provider::Azure, "read the VM size"))? {
        Value::String(size) if !size.is_empty() => Ok(size),
        _ => Err(missing("its VM size")),
    }?;
    let interfaces = machine
        .network_profile
        .into_iter()
        .flat_map(|network| network.network_interfaces)
        .sorted_by_key(|reference| reference.properties.as_ref().is_none_or(|properties| properties.primary != Some(true)))
        .map(|reference| reference.sub_resource.id.ok_or_else(|| missing("an attached network interface's resource ID")))
        .collect::<Result<Vec<_>, _>>()?;
    let interfaces = related(
        "read attached virtual machine network interfaces",
        interfaces.into_iter().unique().map(async |identifier| manager.get::<NetworkInterface>(arm(&identifier, "Microsoft.Network", "networkInterfaces", NETWORK_API)?).await),
    );
    let region = vm.resource.location;
    let zone = vm.zones.into_iter().next();
    let (interfaces, sku) = join(interfaces, azure::sku(manager, &spec.subscription, &region, &size)).await;
    let hardware = sku.as_ref().map_or_else(Hardware::unread, |offering| azure::hardware(offering, &region, zone.as_deref()).0);
    let vcpus = match profile.vm_size_properties.and_then(|details| details.v_cp_us_available) {
        Some(count) => u32::try_from(count).ok().filter(|&count| count > 0),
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
        .map(|address| address.resource.id.ok_or_else(|| missing("an attached public IP address's resource ID")))
        .collect::<Result<Vec<_>, _>>()?;
    let public = related(
        "read virtual machine public IP resources",
        public.into_iter().unique().map(async |identifier| {
            let address: PublicIpAddress = manager.get(arm(&identifier, "Microsoft.Network", "publicIPAddresses", NETWORK_API)?).await?;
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
