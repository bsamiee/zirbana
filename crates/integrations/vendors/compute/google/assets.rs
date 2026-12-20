use core::num::NonZero;
use std::sync::Arc;

use futures::future::join_all;
use google_cloud_compute_v1::model::{Address, AttachedDisk, Disk, Image, Instance, Operation, Snapshot, address, disk, image, snapshot};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_document::machine::assets::{AddressFamily, DiskSlot};
use zirbana_document::provider::google::Compute;

use crate::account::Provider;
use crate::compute::assets::{Attachment, Change, Details, Identity, Kind, Lookup, Object, Receipt, Resource, gibibytes, resource};
use crate::compute::google::{self, addresses, storage};
use crate::compute::lifecycle::OwnedInstance;
use crate::compute::{ALLOCATION_LABEL, lifecycle};
use crate::error::{VendorsError, sdk};
use crate::google::Session;

pub(in crate::compute) async fn find(credential: Arc<Session>, spec: &Compute, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    match object {
        Object::Disk => {
            let client = credential.disks().await?;
            let found = match lookup {
                Lookup::Native(name) => optional(client.get().set_project(&spec.project).set_zone(&spec.zone).set_disk(name).send().await)?,
                Lookup::Attempt(attempt) => storage::recover_volume(&client, spec, attempt).await?,
            };
            match found {
                Some(found) => describe_disk(spec, credential, found).await.map(Some),
                None => Ok(None),
            }
        }
        Object::Snapshot { .. } => {
            let client = credential.snapshots().await?;
            lookup
                .observe(
                    async |name| optional(client.get().set_project(&spec.project).set_snapshot(name).send().await),
                    async |attempt| storage::recover_snapshot(&client, &spec.project, attempt).await,
                    |held: Snapshot| {
                        describe(held.name, held.id, held.status == Some(snapshot::Status::Ready), Details::Snapshot)
                            .map(|observed| observed.owned(held.labels.get(ALLOCATION_LABEL).and_then(|owner| owner.parse().ok())))
                    },
                )
                .await
        }
        Object::Image { .. } => {
            let client = credential.images().await?;
            lookup
                .observe(
                    async |name| optional(client.get().set_project(&spec.project).set_image(name).send().await),
                    async |attempt| storage::recover_image(&client, &spec.project, attempt).await,
                    |held: Image| {
                        describe(held.name, held.id, held.status == Some(image::Status::Ready), Details::Image)
                            .map(|observed| observed.owned(held.labels.get(ALLOCATION_LABEL).and_then(|owner| owner.parse().ok())))
                    },
                )
                .await
        }
        Object::Address => {
            let region = region(spec, credential.clone()).await?;
            let client = credential.addresses().await?;
            let found = match lookup {
                Lookup::Native(name) => optional(client.get().set_project(&spec.project).set_region(&region).set_address(name).send().await)?,
                Lookup::Attempt(attempt) => addresses::recover(&client, &spec.project, &region, attempt).await?,
            };
            let Some(found) = found else { return Ok(None) };
            let ip = found.address.as_deref().map(str::parse).transpose().map_err(sdk(Provider::Google, "decode the public address"))?;
            let assigned = attachments(spec, credential, found.users, |instance| {
                let target = found.address.as_deref()?;
                instance
                    .network_interfaces
                    .iter()
                    .find(|interface| {
                        interface
                            .access_configs
                            .iter()
                            .chain(&interface.ipv_6_access_configs)
                            .any(|config| config.nat_ip.as_deref() == Some(target) || config.external_ipv_6.as_deref() == Some(target))
                    })
                    .and_then(|interface| interface.name.as_deref())
            })
            .await?;
            describe(found.name, found.id, matches!(found.status, Some(address::Status::Reserved | address::Status::InUse)), Details::Address { ip, assigned })
                .map(|observed| Some(observed.owned(found.labels.get(ALLOCATION_LABEL).and_then(|owner| owner.parse().ok()))))
        }
    }
}

pub(in crate::compute) async fn change(credential: Arc<Session>, spec: &Compute, change: Change<'_>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let denied = sdk(Provider::Google, "resolve the Compute Engine asset operation");
    let unconfirmed = VendorsError::unconfirmed;
    let changed = |id: &str, native| Receipt { id: Some(id.to_owned()), native };
    let disk_ref = |name: &str| format!("projects/{}/zones/{}/disks/{name}", spec.project, spec.zone);
    let source_disk = async |disk: &Identity, owner: Option<Uuid>, session: &Session| {
        let id = numeric(&disk.immutable)?;
        let client = session.disks().await?;
        let disk = storage::disk(&client, spec, &disk.id, id).await?;
        current_owner(&disk.labels, owner).then_some(disk).ok_or_else(|| denied("the disk has different allocation ownership"))
    };
    match change {
        Change::CreateDisk { size, snapshot } => {
            let snapshots = match snapshot {
                Some(source) => {
                    let client = credential.snapshots().await?;
                    let found = client.get().set_project(&spec.project).set_snapshot(&source.id).send().await.map_err(sdk(Provider::Google, "observe the Compute Engine source snapshot"))?;
                    (found.id == Some(numeric(&source.immutable)?) && found.name.as_deref() == Some(source.id.as_str()) && found.status == Some(snapshot::Status::Ready))
                        .then_some(())
                        .ok_or_else(|| denied("the source snapshot changed or is still being created"))?;
                    Some(format!("projects/{}/global/snapshots/{}", spec.project, source.id))
                }
                None => None,
            };
            let client = credential.disks().await?;
            let new = Disk::new().set_size_gb(NonZero::<i64>::from(gibibytes(Provider::Google, size)?).get()).set_or_clear_source_snapshot(snapshots);
            let (name, operation) = storage::volume(&client, spec, new, attempt).await?;
            zonal(&name, Some(operation), None, attempt).map_err(unconfirmed)
        }
        Change::AdoptDisk { disk } => {
            let client = credential.disks().await?;
            let native = numeric(&disk.immutable)?;
            let operation = storage::adopt(&client, spec, &disk.id, native, attempt).await?;
            zonal(&disk.id, operation, Some(native), attempt).map_err(unconfirmed)
        }
        Change::GrowDisk { disk, size, owner } => {
            let current = source_disk(disk, owner, &credential).await?;
            let client = credential.disks().await?;
            let size = gibibytes(Provider::Google, size)?;
            let operation = storage::grow(&client, spec, &current, size, attempt).await?;
            zonal(&disk.id, operation, current.id, attempt).map_err(unconfirmed)
        }
        Change::AttachDisk { disk, machine, slot, owner } => {
            let requested = match slot {
                Some(DiskSlot::Device(device)) => Some(device.as_str()),
                None => None,
                Some(DiskSlot::Lun(_)) => return Err(denied("a Compute Engine attachment uses a device name")),
            };
            let client = google::client(credential.clone()).await?;
            let (current_result, prerequisite) = futures::join!(machine_observed(spec, machine, &client), source_disk(disk, owner, &credential));
            let current = current_result?;
            prerequisite?;
            let source = disk_ref(&disk.id);
            let device_name = requested
                .or_else(|| {
                    let target = google::resource(spec, &source);
                    current
                        .disks
                        .iter()
                        .find(|attached| attached.source.as_deref().is_some_and(|path| google::resource(spec, path) == target))
                        .and_then(|attached| attached.device_name.as_deref())
                })
                .unwrap_or(&disk.id);
            let body = AttachedDisk::new().set_device_name(device_name).set_source(source).set_auto_delete(false);
            let native = storage::attach(&client, spec, machine.id, &current, body, attempt).await?;
            Ok(changed(&disk.id, native.map(lifecycle::Receipt::Google)))
        }
        Change::DetachDisk { disk, machine, interface, owner } => {
            let client = google::client(credential.clone()).await?;
            let (current_result, prerequisite) = futures::join!(machine_observed(spec, machine, &client), source_disk(disk, owner, &credential));
            let current = current_result?;
            prerequisite?;
            let native = storage::detach(&client, spec, machine.id, &current, (interface, &disk_ref(&disk.id)), attempt).await?;
            Ok(changed(&disk.id, native.map(lifecycle::Receipt::Google)))
        }
        Change::CaptureSnapshot { disk, owner } => {
            source_disk(disk, owner, &credential).await?;
            let client = credential.snapshots().await?;
            let (name, operation) = storage::snapshot(&client, &spec.project, &disk_ref(&disk.id), attempt).await?;
            scoped(name, &operation, None, None, attempt).map_err(unconfirmed)
        }
        Change::CaptureImage { machine } => {
            let current = machine_observed(spec, machine, &google::client(credential.clone()).await?).await?;
            let disk = current
                .disks
                .iter()
                .filter(|disk| disk.boot == Some(true))
                .exactly_one()
                .ok()
                .and_then(|disk| disk.source.as_deref())
                .ok_or_else(|| denied("image capture requires a single persistent boot disk"))?;
            let client = credential.images().await?;
            let (name, operation) = storage::image(&client, &spec.project, disk, attempt).await?;
            scoped(name, &operation, None, None, attempt).map_err(unconfirmed)
        }
        Change::ReserveAddress { family: AddressFamily::Ipv4 } => {
            let region = region(spec, credential.clone()).await?;
            let client = credential.addresses().await?;
            let body = Address::new().set_address_type(address::AddressType::External).set_ip_version(address::IpVersion::Ipv4);
            let (name, operation) = addresses::reserve(&client, &spec.project, &region, body, attempt).await?;
            scoped(name, &operation, Some(region), None, attempt).map_err(unconfirmed)
        }
        Change::ReserveAddress { .. } => Err(denied("a Compute Engine external IPv6 range needs a subnet and an endpoint type")),
        Change::AssignAddress { configuration: Some(_), .. } => Err(denied("a Compute Engine address assignment does not support a named access configuration")),
        Change::AssignAddress { address, machine, interface, configuration: None } | Change::UnassignAddress { address, machine, interface } => {
            let expected = numeric(&address.immutable)?;
            let region = region(spec, credential.clone()).await?;
            let client = credential.addresses().await?;
            let found = client.get().set_project(&spec.project).set_region(&region).set_address(&address.id).send().await.map_err(sdk(Provider::Google, "read the regional public address"))?;
            (found.id == Some(expected) && found.name.as_deref() == Some(address.id.as_str()))
                .then_some(())
                .ok_or_else(|| denied("the address no longer has the recorded identity"))?;
            let subnet_client = google::client(credential).await?;
            let current = machine_observed(spec, machine, &subnet_client).await?;
            let native = match change {
                Change::AssignAddress { .. } => {
                    let interface = interface
                        .or(match current.network_interfaces.as_slice() {
                            [nic] => nic.name.as_deref(),
                            _ => None,
                        })
                        .ok_or_else(|| denied("select the destination network interface"))?;
                    addresses::associate(&subnet_client, spec, machine.id, &current, interface, &found, attempt).await
                }
                _ => addresses::disassociate(&subnet_client, spec, machine.id, &current, interface, &found, attempt).await,
            }?;
            Ok(changed(&address.id, native.map(lifecycle::Receipt::Google)))
        }
    }
}

fn current_owner(labels: &std::collections::HashMap<String, String>, expected: Option<Uuid>) -> bool {
    let expected = expected.map(|owner| owner.to_string());
    labels.get(ALLOCATION_LABEL) == expected.as_ref()
}

async fn machine_observed(spec: &Compute, machine: OwnedInstance<'_>, client: &google_cloud_compute_v1::client::Instances) -> Result<Instance, VendorsError> {
    let current = google::existing(spec, machine.id, numeric(machine.immutable_id)?, client).await?;
    current_owner(&current.labels, machine.allocation)
        .then_some(current)
        .ok_or_else(|| sdk(Provider::Google, "resolve the Compute Engine instance ownership")("the instance has a different allocation"))
}

async fn region(spec: &Compute, credential: Arc<Session>) -> Result<String, VendorsError> {
    let client = credential.zones().await?;
    let zone = client.get().set_project(&spec.project).set_zone(&spec.zone).send().await.map_err(sdk(Provider::Google, "locate the Compute Engine zone"))?;
    zone.region
        .as_deref()
        .and_then(|url| url.rsplit('/').next())
        .filter(|region| !region.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| sdk(Provider::Google, "locate the Compute Engine region")(spec.zone.as_str()))
}

async fn describe_disk(spec: &Compute, credential: Arc<Session>, held: Disk) -> Result<Resource, VendorsError> {
    let bytes = held
        .size_gb
        .and_then(|gib| u64::try_from(gib).ok())
        .map(|gib| bytesize::ByteSize::gib(gib).as_u64())
        .ok_or_else(|| sdk(Provider::Google, "read the Compute Engine disk size")("the disk has no usable size"))?;
    let owner = held.labels.get(ALLOCATION_LABEL).and_then(|label| label.parse().ok());
    let attached = attachments(spec, credential, held.users, |instance| {
        instance
            .disks
            .iter()
            .find(|disk| disk.source.as_ref().is_some_and(|source| held.self_link.as_ref().is_some_and(|link| google::resource(spec, source) == google::resource(spec, link))))
            .and_then(|disk| disk.device_name.as_deref())
    })
    .await?;
    let mut observed = describe(held.name, held.id, held.status == Some(disk::Status::Ready), Details::Disk { bytes: Some(bytes), attached })?;
    observed.owner = owner;
    Ok(observed)
}

fn describe(name: Option<String>, id: Option<u64>, ready: bool, details: Details) -> Result<Resource, VendorsError> {
    let (name, id) = name.zip(id).ok_or_else(|| sdk(Provider::Google, "observe the Compute Engine asset")("the response omitted its name or numeric ID"))?;
    Ok(resource(&name, &id.to_string(), ready, details))
}

async fn attachments(spec: &Compute, credential: Arc<Session>, users: Vec<String>, selected: impl Fn(&Instance) -> Option<&str>) -> Result<Vec<Attachment>, VendorsError> {
    let users = users
        .iter()
        .map(|user| {
            let target = google::resource(spec, user);
            match target.split('/').collect_tuple() {
                Some(("zones", zone, "instances", machine)) if !zone.is_empty() && !machine.is_empty() => Ok((machine, zone)),
                _ => Err(sdk(Provider::Google, "resolve the Compute Engine attachment")(format!("unsupported attachment target {user}"))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    if users.is_empty() {
        return Ok(Vec::new());
    }
    let client = google::client(credential).await?;
    join_all(users.into_iter().map(async |(machine, zone)| {
        let found = optional(client.get().set_project(&spec.project).set_zone(zone).set_instance(machine).send().await)?;
        let interface = found.as_ref().and_then(&selected).map(str::to_owned);
        Ok(Attachment { machine: machine.to_owned(), interface })
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()
}

fn optional<T>(found: Result<T, google_cloud_gax::error::Error>) -> Result<Option<T>, VendorsError> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.http_status_code() == Some(404) => Ok(None),
        Err(error) => Err(sdk(Provider::Google, "observe the Compute Engine asset")(error)),
    }
}

fn numeric(id: &str) -> Result<u64, VendorsError> { id.parse().map_err(sdk(Provider::Google, "decode the Compute Engine immutable ID")) }

fn zonal(id: &str, operation: Option<Operation>, immutable: Option<u64>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let native = operation.map(|operation| google::receipt(id.to_owned(), &operation, immutable, attempt).map(lifecycle::Receipt::Google)).transpose()?;
    Ok(Receipt { id: Some(id.to_owned()), native })
}

fn scoped(id: String, operation: &Operation, region: Option<String>, immutable: Option<u64>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let native = google::receipt(id.clone(), operation, immutable, attempt)?.operation.map(|operation| lifecycle::Receipt::GoogleResource { operation, region });
    Ok(Receipt { id: Some(id), native })
}

pub(in crate::compute) async fn retire(credential: Arc<Session>, spec: &Compute, kind: Kind, identity: &Identity, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let immutable = numeric(&identity.immutable)?;
    let request = attempt.to_string();
    let id = identity.id.as_str();
    let submit = |error| sdk(Provider::Google, "retire the owned Compute Engine asset")(error).mutation();
    match kind {
        Kind::Disk => {
            let client = credential.disks().await?;
            let native = client.delete().set_project(&spec.project).set_zone(&spec.zone).set_disk(id).set_request_id(request).with_idempotency(true).send().await.map_err(submit)?;
            zonal(id, Some(native), Some(immutable), attempt).map_err(VendorsError::unconfirmed)
        }
        Kind::Snapshot => {
            let client = credential.snapshots().await?;
            let native = client.delete().set_project(&spec.project).set_snapshot(id).set_request_id(request).with_idempotency(true).send().await.map_err(submit)?;
            scoped(identity.id.clone(), &native, None, Some(immutable), attempt).map_err(VendorsError::unconfirmed)
        }
        Kind::Image => {
            let client = credential.images().await?;
            let native = client.delete().set_project(&spec.project).set_image(id).set_request_id(request).with_idempotency(true).send().await.map_err(submit)?;
            scoped(identity.id.clone(), &native, None, Some(immutable), attempt).map_err(VendorsError::unconfirmed)
        }
        Kind::Address => {
            let region = region(spec, credential.clone()).await?;
            let client = credential.addresses().await?;
            let native = client.delete().set_project(&spec.project).set_region(&region).set_address(id).set_request_id(request).with_idempotency(true).send().await.map_err(submit)?;
            scoped(identity.id.clone(), &native, Some(region), Some(immutable), attempt).map_err(VendorsError::unconfirmed)
        }
    }
}
