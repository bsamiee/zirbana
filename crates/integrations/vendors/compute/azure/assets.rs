use azure_core::http::headers::ETAG;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Request};
use futures::future::join_all;
use itertools::Itertools;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;
use zirbana_document::machine::assets::DiskSlot;
use zirbana_document::provider::azure::VirtualMachine;

use crate::account::Provider;
use crate::azure::compute::{self, Image, Volume};
use crate::azure::network::NetworkInterface;
use crate::azure::{COMPUTE_API, DISK_API, NETWORK_API, Resource, ResourceManager, Revision, arm};
use crate::compute::assets::{self, Attachment, Change, Details, Identity, Kind, Lookup, Object, Receipt, gibibytes, resource};
use crate::compute::azure::{self, addresses, storage, vm_url};
use crate::compute::{ALLOCATION_LABEL, lifecycle};
use crate::error::{VendorsError, sdk};

pub(in crate::compute) async fn find(manager: &ResourceManager, spec: &VirtualMachine, group: &str, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<assets::Resource>, VendorsError> {
    let location = (spec.subscription.as_str(), group);
    match object {
        Object::Disk => {
            let found = match lookup {
                Lookup::Native(id) => compute(manager, spec, id, "disks", DISK_API).await?,
                Lookup::Attempt(attempt) => storage::recover_volume(manager, location, attempt).await?,
            };
            match found {
                Some(found) => describe_disk(manager, spec, found).await.map(Some),
                None => Ok(None),
            }
        }
        Object::Snapshot { disk } =>
            lookup
                .observe(
                    async |id| compute(manager, spec, id, "snapshots", DISK_API).await,
                    async |attempt| match disk {
                        Some(disk) => storage::recover_snapshot(manager, location, &disk.id, attempt).await,
                        None => Ok(None),
                    },
                    |held: Resource<Volume>| {
                        require_location(held.location.as_deref(), &spec.region)?;
                        let properties = held.properties.as_ref().ok_or_else(|| missing("snapshot properties"))?;
                        let immutable = properties.unique_id.as_deref().ok_or_else(|| missing("snapshot unique ID"))?;
                        let id = held.id.as_deref().ok_or_else(|| missing("snapshot ARM ID"))?;
                        let owner = held.tag(ALLOCATION_LABEL).and_then(|tag| tag.parse().ok());
                        Ok(resource(id, immutable, properties.provisioning_state == Some(PollerStatus::Succeeded), Details::Snapshot).owned(owner))
                    },
                )
                .await,
        Object::Image { machine } =>
            lookup
                .observe(
                    async |id| compute(manager, spec, id, "images", COMPUTE_API).await,
                    async |attempt| match machine {
                        Some(machine) => storage::recover_image(manager, location, machine.id, attempt).await,
                        None => Ok(None),
                    },
                    |held: Resource<Image>| {
                        require_location(held.location.as_deref(), &spec.region)?;
                        let owner = held.tag(ALLOCATION_LABEL).filter(|tag| !tag.is_empty()).ok_or_else(|| missing("image ownership identity"))?;
                        let id = held.id.as_deref().ok_or_else(|| missing("image ARM ID"))?;
                        let properties = held.properties.as_ref().ok_or_else(|| missing("image properties"))?;
                        Ok(resource(id, owner, properties.provisioning_state == Some(PollerStatus::Succeeded), Details::Image).owned(owner.parse().ok()))
                    },
                )
                .await,
        Object::Address => {
            let found = match lookup {
                Lookup::Native(id) => manager.find(&arm(&spec.subscription, id, "Microsoft.Network", "publicIPAddresses", NETWORK_API)?).await?,
                Lookup::Attempt(attempt) => addresses::recover(manager, location, attempt).await?,
            };
            let Some(held) = found else { return Ok(None) };
            require_location(held.location.as_deref(), &spec.region)?;
            let id = held.id.as_deref().ok_or_else(|| missing("public address ARM ID"))?;
            let properties = held.properties.as_ref().ok_or_else(|| missing("public address properties"))?;
            let owner = held.tag(ALLOCATION_LABEL).and_then(|tag| tag.parse().ok());
            let immutable = properties.resource_guid.as_deref().ok_or_else(|| missing("public address resource GUID"))?;
            let ip = properties.ip_address.as_deref().map(str::parse).transpose().map_err(sdk(Provider::Azure, "decode the public address"))?;
            let ip_config =
                properties.ip_configuration.as_ref().map(|configuration| configuration.id.as_deref().ok_or_else(|| missing("public address IP configuration ID"))).transpose()?;
            let mut assigned = match ip_config {
                Some(target) => {
                    let attached = target
                        .rsplit_once('/')
                        .and_then(|(parent, _)| parent.rsplit_once('/'))
                        .filter(|(_, hierarchy)| hierarchy.eq_ignore_ascii_case("ipConfigurations"))
                        .and_then(|(nic, _)| arm(&spec.subscription, nic, "Microsoft.Network", "networkInterfaces", NETWORK_API).ok().map(|url| (nic, url)));
                    match attached {
                        Some((nic, url)) => {
                            let interface: Resource<NetworkInterface> = manager.get(url).await?;
                            let machine = interface.properties.and_then(|assignment| assignment.virtual_machine).and_then(|vm| vm.id).unwrap_or_else(|| nic.to_owned());
                            vec![Attachment { machine, interface: Some(nic.to_owned()) }]
                        }
                        None => vec![Attachment { machine: target.to_owned(), interface: None }],
                    }
                }
                None => Vec::new(),
            };
            assigned.extend(
                properties
                    .nat_gateway
                    .as_ref()
                    .map(|gateway| gateway.id.as_deref().ok_or_else(|| missing("public address NAT gateway ID")))
                    .transpose()?
                    .map(|gateway| Attachment { machine: gateway.to_owned(), interface: None }),
            );
            Ok(Some(resource(id, immutable, properties.provisioning_state == Some(PollerStatus::Succeeded), Details::Address { ip, assigned }).owned(owner)))
        }
    }
}

pub(in crate::compute) async fn change(manager: &ResourceManager, spec: &VirtualMachine, group: &str, change: Change<'_>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let location = (spec.subscription.as_str(), group);
    let locality = (location.0, location.1, spec.region.as_str());
    let denied = sdk(Provider::Azure, "resolve the Azure asset operation");
    let changed = |id: &str, native: Option<azure::AzureReceipt>| Receipt { id: Some(id.to_owned()), native: native.map(lifecycle::Receipt::Azure) };
    let created = |native: azure::AzureReceipt| Receipt { id: Some(native.id().to_owned()), native: Some(lifecycle::Receipt::Azure(native)) };
    match change {
        Change::CreateDisk { size, snapshot } => storage::volume(manager, spec, group, gibibytes(Provider::Azure, size)?, snapshot, attempt).await.map(created),
        Change::AdoptDisk { disk } => storage::adopt(manager, &spec.subscription, disk, attempt).await.map(|native| changed(&disk.id, native)),
        Change::GrowDisk { disk, size, owner } => storage::grow(manager, &spec.subscription, disk, owner, gibibytes(Provider::Azure, size)?, attempt).await.map(|native| changed(&disk.id, native)),
        Change::AttachDisk { disk, machine, slot, owner } => {
            let lun = match slot {
                Some(DiskSlot::Lun(lun)) => Some(disk_lun(*lun)?),
                None => None,
                Some(DiskSlot::Device(_)) => return Err(denied("an Azure data disk attachment uses a logical unit number")),
            };
            storage::attachment(manager, spec, machine, disk, owner, storage::AttachmentChange::Attach { lun }, attempt).await.map(|native| changed(&disk.id, native))
        }
        Change::DetachDisk { disk, machine, interface, owner } => {
            let lun = interface.map(|value| value.parse::<u32>().map_err(sdk(Provider::Azure, "represent the logical unit number")).and_then(disk_lun)).transpose()?;
            storage::attachment(manager, spec, machine, disk, owner, storage::AttachmentChange::Detach { lun }, attempt).await.map(|native| changed(&disk.id, native))
        }
        Change::CaptureSnapshot { disk, owner } => storage::snapshot(manager, disk, owner, locality, attempt).await.map(created),
        Change::CaptureImage { machine } => {
            let url = vm_url(spec, machine.id)?;
            azure::identified(spec, machine, &url, manager).await?;
            storage::image(manager, machine.id, locality, attempt).await.map(created)
        }
        Change::ReserveAddress { family } => addresses::reserve(manager, location, &spec.region, family, attempt).await.map(created),
        Change::AssignAddress { address, machine, interface, .. } | Change::UnassignAddress { address, machine, interface } => {
            fn id_of(candidate: &compute::Interface) -> Option<&str> { candidate.id.as_deref() }
            let (configuration, attach) = match change {
                Change::AssignAddress { configuration, .. } => (configuration, true),
                _ => (None, false),
            };
            let vm = azure::identified(spec, machine, &vm_url(spec, machine.id)?, manager).await?;
            let profiles = vm.properties.and_then(|config| config.network_profile).ok_or_else(|| denied("the virtual machine has no network profile"))?;
            let ambiguous = || denied("select the virtual machine network interface by ARM ID");
            let nic = match (interface, profiles.network_interfaces.as_slice()) {
                (Some(declared), list) => list.iter().filter_map(id_of).filter(|candidate| candidate.eq_ignore_ascii_case(declared)).exactly_one().map_err(|_| ambiguous())?,
                (None, [single]) => id_of(single).ok_or_else(ambiguous)?,
                (None, list) if attach => list
                    .iter()
                    .filter(|candidate| candidate.properties.as_ref().is_some_and(|settings| settings.primary == Some(true)))
                    .filter_map(id_of)
                    .exactly_one()
                    .map_err(|_| ambiguous())?,
                (None, _) => return Err(ambiguous()),
            };
            addresses::assignment(manager, &spec.subscription, nic, configuration, address, attempt, attach).await.map(|native| changed(&address.id, native))
        }
    }
}

async fn compute<T: DeserializeOwned>(manager: &ResourceManager, spec: &VirtualMachine, id: &str, kind: &str, api: &str) -> Result<Option<T>, VendorsError> {
    manager.find(&arm(&spec.subscription, id, "Microsoft.Compute", kind, api)?).await
}

async fn describe_disk(manager: &ResourceManager, spec: &VirtualMachine, held: Resource<Volume>) -> Result<assets::Resource, VendorsError> {
    require_location(held.location.as_deref(), &spec.region)?;
    spec.zone
        .as_ref()
        .is_none_or(|zone| held.zones.contains(zone))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Azure, "locate the Azure asset")(format!("found zones [{}], expected zone {}", held.zones.iter().join(", "), spec.zone.as_deref().unwrap_or("none"))))?;
    let id = held.id.as_deref().ok_or_else(|| missing("disk ARM ID"))?;
    let properties = held.properties.as_ref().ok_or_else(|| missing("disk properties"))?;
    let owner = held.tag(ALLOCATION_LABEL).and_then(|tag| tag.parse().ok());
    let immutable = properties.unique_id.as_deref().ok_or_else(|| missing("disk unique ID"))?;
    let bytes = properties
        .disk_size_bytes
        .or_else(|| properties.disk_size_gb.and_then(|gib| u64::try_from(gib).ok()).map(|gib| bytesize::ByteSize::gib(gib).as_u64()))
        .ok_or_else(|| missing("disk capacity"))?;
    let attached = join_all(held.managed_by.into_iter().chain(held.managed_by_extended).unique_by(|machine| machine.to_ascii_lowercase()).map(async |machine| {
        let current: Resource<compute::VirtualMachine> = manager.get(vm_url(spec, &machine)?).await?;
        let interface = current
            .properties
            .and_then(|machine_properties| machine_properties.storage_profile)
            .and_then(|storage| storage.data_disks.into_iter().find(|disk| matches_disk(disk, id)))
            .map(|disk| disk.lun.to_string());
        Ok::<_, VendorsError>(Attachment { machine, interface })
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    Ok(resource(id, immutable, properties.provisioning_state == Some(PollerStatus::Succeeded), Details::Disk { bytes: Some(bytes), attached }).owned(owner))
}

fn require_location(location: Option<&str>, region: &str) -> Result<(), VendorsError> {
    location
        .is_some_and(|actual| actual.eq_ignore_ascii_case(region))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Azure, "locate the Azure asset")(format!("found region {}, expected {region}", location.unwrap_or("none"))))
}

fn disk_lun(lun: u32) -> Result<i32, VendorsError> { i32::try_from(lun).map_err(sdk(Provider::Azure, "represent the logical unit number")) }

fn matches_disk(disk: &compute::DataDisk, id: &str) -> bool {
    disk.managed_disk.as_ref().and_then(|managed| managed.id.as_deref()).is_some_and(|native| native.eq_ignore_ascii_case(id))
}

fn missing(field: &str) -> VendorsError { sdk(Provider::Azure, "observe the Azure asset")(format!("the response omitted {field}")) }

pub(in crate::compute) async fn retire(manager: &ResourceManager, spec: &VirtualMachine, kind: Kind, identity: &Identity, owner: Uuid, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let (namespace, resource_type, api) = match kind {
        Kind::Disk => ("Microsoft.Compute", "disks", DISK_API),
        Kind::Snapshot => ("Microsoft.Compute", "snapshots", DISK_API),
        Kind::Image => ("Microsoft.Compute", "images", COMPUTE_API),
        Kind::Address => ("Microsoft.Network", "publicIPAddresses", NETWORK_API),
    };
    let url = arm(&spec.subscription, &identity.id, namespace, resource_type, api)?;
    let response = match manager.send(Request::new(url.clone(), Method::Get)).await {
        Err(error) if error.http_status() == Some(azure_core::http::StatusCode::NotFound) => return Ok(Receipt::identified(&identity.id)),
        response => response.map_err(sdk(Provider::Azure, "observe the asset before retirement"))?,
    };
    let body: Resource<Value> = zirbana_document::wire::read(response.body().as_ref()).map_err(sdk(Provider::Azure, "decode the asset before retirement"))?;
    let immutable = match kind {
        Kind::Disk | Kind::Snapshot => body.properties.as_ref().and_then(|properties| properties.get("uniqueId").and_then(Value::as_str)),
        Kind::Address => body.properties.as_ref().and_then(|properties| properties.get("resourceGuid").and_then(Value::as_str)),
        Kind::Image => body.tag(ALLOCATION_LABEL),
    };
    let detached = match kind {
        Kind::Disk => body.managed_by.is_none() && body.managed_by_extended.is_empty(),
        Kind::Address => body.properties.as_ref().is_none_or(|properties| ["ipConfiguration", "natGateway"].into_iter().all(|field| properties.get(field).is_none_or(Value::is_null))),
        Kind::Snapshot | Kind::Image => true,
    };
    let enough = body.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&identity.id))
        && immutable.is_some_and(|value| value.eq_ignore_ascii_case(&identity.immutable))
        && body.tag(ALLOCATION_LABEL) == Some(owner.to_string().as_str())
        && detached;
    enough.then_some(()).ok_or_else(|| sdk(Provider::Azure, "match the asset before retirement")(identity.id.clone()))?;
    let revision = body.etag.as_deref().or_else(|| response.headers().get_optional_str(&ETAG)).map(Revision::Match);
    let accepted = match manager.mutate("delete the owned asset", Method::Delete, &url, revision, Some(attempt), None::<&Value>).await {
        Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => return Ok(Receipt::identified(&identity.id)),
        result => result?,
    };
    let native = azure::receipt(&url, &url, &accepted, Some(identity.immutable.clone()), false).map_err(VendorsError::unconfirmed)?;
    Ok(Receipt { id: Some(identity.id.clone()), native: Some(lifecycle::Receipt::Azure(native)) })
}
