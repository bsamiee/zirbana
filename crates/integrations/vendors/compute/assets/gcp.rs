use futures::future::try_join_all;
use google_cloud_auth::credentials::Credentials;
use google_cloud_compute_v1::client::{Addresses, Disks, Images, Snapshots, Zones};
use google_cloud_compute_v1::model::{Address, AttachedDisk, Disk, Image, Instance, Operation, Snapshot, address, disk, image, snapshot};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_document::provider::google::Compute;
use zirbana_document::machine::assets::{AddressFamily, DiskSlot};

use super::{Attachment, Change, Details, Identity, Lookup, Object, Receipt, Resource, gibibytes, resource};
use crate::account::Provider;
use crate::compute::google::{self, addresses, storage};
use crate::compute::{ALLOCATION_LABEL, AllocationError, lifecycle};
use crate::error::{VendorsError, sdk};

pub(super) async fn find(credential: Credentials, spec: &Compute, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    let client_error = sdk(Provider::Google, "connect to the Compute Engine asset API");
    match object {
        Object::Disk => {
            let client = Disks::builder().with_credentials(credential.clone()).build().await.map_err(client_error)?;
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
            let client = Snapshots::builder().with_credentials(credential).build().await.map_err(client_error)?;
            lookup
                .observe(
                    async |name| optional(client.get().set_project(&spec.project).set_snapshot(name).send().await),
                    async |attempt| storage::recover_snapshot(&client, &spec.project, attempt).await,
                    |held: Snapshot| describe(held.name, held.id, held.status == Some(snapshot::Status::Ready), Details::Snapshot),
                )
                .await
        }
        Object::Image { .. } => {
            let client = Images::builder().with_credentials(credential).build().await.map_err(client_error)?;
            lookup
                .observe(
                    async |name| optional(client.get().set_project(&spec.project).set_image(name).send().await),
                    async |attempt| storage::recover_image(&client, &spec.project, attempt).await,
                    |held: Image| describe(held.name, held.id, held.status == Some(image::Status::Ready), Details::Image),
                )
                .await
        }
        Object::Address => {
            let region = region(spec, credential.clone()).await?;
            let client = Addresses::builder().with_credentials(credential.clone()).build().await.map_err(client_error)?;
            let found = match lookup {
                Lookup::Native(name) => optional(client.get().set_project(&spec.project).set_region(&region).set_address(name).send().await)?,
                Lookup::Attempt(attempt) => addresses::recover(&client, &spec.project, &region, attempt).await?,
            };
            let Some(found) = found else { return Ok(None) };
            let ip = found.address.as_deref().map(str::parse).transpose().map_err(sdk(Provider::Google, "decode the public address"))?;
            let assigned = attachments(spec, credential, found.users, |instance| {
                instance
                    .network_interfaces
                    .iter()
                    .find(|interface| interface.access_configs.iter().any(|config| config.nat_ip.is_some() && config.nat_ip == found.address))
                    .and_then(|interface| interface.name.as_deref())
            })
            .await?;
            describe(found.name, found.id, matches!(found.status, Some(address::Status::Reserved | address::Status::InUse)), Details::Address { ip, assigned }).map(Some)
        }
    }
}

pub(super) async fn change(credential: Credentials, spec: &Compute, change: Change<'_>, attempt: Uuid) -> Result<Receipt, AllocationError> {
    let denied = |reason| AllocationError::Rejected(sdk(Provider::Google, "resolve the Compute Engine asset operation")(reason));
    let client_error = |error| AllocationError::Rejected(sdk(Provider::Google, "connect to the Compute Engine asset API")(error));
    let unconfirmed = AllocationError::Unconfirmed;
    let changed = |id: &str, native| Receipt { id: Some(id.to_owned()), native };
    let disk_ref = |name: &str| format!("projects/{}/zones/{}/disks/{name}", spec.project, spec.zone);
    let source_disk = async |disk: &Identity, credential: Credentials| {
        let id = numeric(&disk.immutable)?;
        let client = Disks::builder().with_credentials(credential).build().await.map_err(client_error)?;
        storage::disk(&client, spec, &disk.id, id).await.map_err(AllocationError::Rejected)
    };
    match change {
        Change::CreateDisk { size, snapshot } => {
            let client = Disks::builder().with_credentials(credential).build().await.map_err(client_error)?;
            let new = Disk::new()
                .set_size_gb(i64::from(gibibytes(Provider::Google, size)?.get()))
                .set_or_clear_source_snapshot(snapshot.map(|source| format!("projects/{}/global/snapshots/{}", spec.project, source.id)));
            let (name, operation) = storage::volume(&client, spec, new, attempt).await.map_err(unconfirmed)?;
            zonal(&name, Some(operation), None, attempt).map_err(unconfirmed)
        }
        Change::AdoptDisk { disk } | Change::GrowDisk { disk, .. } => {
            let client = Disks::builder().with_credentials(credential).build().await.map_err(client_error)?;
            let native = numeric(&disk.immutable)?;
            let operation = match change {
                Change::AdoptDisk { .. } => storage::adopt(&client, spec, &disk.id, native, attempt).await,
                Change::GrowDisk { size, .. } => storage::grow(&client, spec, &disk.id, native, gibibytes(Provider::Google, size)?, attempt).await,
                _ => unreachable!(),
            }
            .map_err(unconfirmed)?;
            zonal(&disk.id, operation, Some(native), attempt).map_err(unconfirmed)
        }
        Change::AttachDisk { disk, machine, slot, .. } => {
            source_disk(disk, credential.clone()).await?;
            let client = google::client(credential).await.map_err(AllocationError::Rejected)?;
            let device_name = match slot {
                Some(DiskSlot::Device(device)) => device,
                None => &disk.id,
                Some(DiskSlot::Lun(_)) => return Err(denied("a Compute Engine attachment uses a device name")),
            };
            let body = AttachedDisk::new().set_device_name(device_name).set_source(disk_ref(&disk.id)).set_auto_delete(false);
            let native = storage::attach(&client, spec, machine.id, numeric(machine.immutable_id)?, body, attempt).await.map_err(unconfirmed)?;
            Ok(changed(&disk.id, native.map(lifecycle::Receipt::Google)))
        }
        Change::DetachDisk { disk, machine, interface, .. } => {
            source_disk(disk, credential.clone()).await?;
            let client = google::client(credential).await.map_err(AllocationError::Rejected)?;
            let native = storage::detach(&client, spec, machine.id, numeric(machine.immutable_id)?, (interface.unwrap_or(&disk.id), &disk_ref(&disk.id)), attempt).await.map_err(unconfirmed)?;
            Ok(changed(&disk.id, native.map(lifecycle::Receipt::Google)))
        }
        Change::CaptureSnapshot { disk, .. } => {
            source_disk(disk, credential.clone()).await?;
            let client = Snapshots::builder().with_credentials(credential).build().await.map_err(client_error)?;
            let (name, operation) = storage::snapshot(&client, &spec.project, &disk_ref(&disk.id), attempt).await.map_err(unconfirmed)?;
            scoped(name, operation, None, attempt).map_err(unconfirmed)
        }
        Change::CaptureImage { machine } => {
            let current = google::existing(spec, machine.id, numeric(machine.immutable_id)?, &google::client(credential.clone()).await.map_err(AllocationError::Rejected)?)
                .await
                .map_err(AllocationError::Rejected)?;
            let disk = current
                .disks
                .iter()
                .filter_map(|disk| (disk.boot == Some(true)).then_some(disk.source.as_deref()).flatten())
                .exactly_one()
                .map_err(|_| denied("image capture requires a single persistent boot disk"))?;
            let client = Images::builder().with_credentials(credential).build().await.map_err(client_error)?;
            let (name, operation) = storage::image(&client, &spec.project, disk, attempt).await.map_err(unconfirmed)?;
            scoped(name, operation, None, attempt).map_err(unconfirmed)
        }
        Change::ReserveAddress { family: AddressFamily::Ipv4 } => {
            let region = region(spec, credential.clone()).await.map_err(AllocationError::Rejected)?;
            let client = Addresses::builder().with_credentials(credential).build().await.map_err(client_error)?;
            let body = Address::new().set_address_type(address::AddressType::External).set_ip_version(address::IpVersion::Ipv4);
            let (name, operation) = addresses::reserve(&client, &spec.project, &region, body, attempt).await.map_err(unconfirmed)?;
            scoped(name, operation, Some(region), attempt).map_err(unconfirmed)
        }
        Change::ReserveAddress { .. } => Err(denied("a Compute Engine external IPv6 range needs a subnet and an endpoint type")),
        Change::AssignAddress { address, machine, interface, .. } | Change::UnassignAddress { address, machine, interface } => {
            let region = region(spec, credential.clone()).await.map_err(AllocationError::Rejected)?;
            let client = Addresses::builder().with_credentials(credential.clone()).build().await.map_err(client_error)?;
            let found = client
                .get()
                .set_project(&spec.project)
                .set_region(&region)
                .set_address(&address.id)
                .send()
                .await
                .map_err(|error| AllocationError::Rejected(sdk(Provider::Google, "read the regional public address")(error)))?;
            (found.id == Some(numeric(&address.immutable)?)).then_some(()).ok_or_else(|| denied("the address no longer has the recorded numeric identity"))?;
            let client = google::client(credential).await.map_err(AllocationError::Rejected)?;
            let instance = numeric(machine.immutable_id)?;
            let native = match change {
                Change::AssignAddress { .. } => {
                    let current = google::existing(spec, machine.id, instance, &client).await.map_err(AllocationError::Rejected)?;
                    let interface = interface
                        .or_else(|| match current.network_interfaces.as_slice() {
                            [interface] => interface.name.as_deref(),
                            _ => None,
                        })
                        .ok_or_else(|| denied("select the destination network interface"))?;
                    addresses::associate(&client, spec, machine.id, instance, interface, &found, attempt).await
                }
                _ => addresses::disassociate(&client, spec, (machine.id, instance), interface, &found, attempt).await,
            }
            .map_err(unconfirmed)?;
            Ok(changed(&address.id, native.map(lifecycle::Receipt::Google)))
        }
    }
}

async fn region(spec: &Compute, credential: Credentials) -> Result<String, VendorsError> {
    let client = Zones::builder().with_credentials(credential).build().await.map_err(sdk(Provider::Google, "connect to the Compute Engine zone API"))?;
    let zone = client.get().set_project(&spec.project).set_zone(&spec.zone).send().await.map_err(sdk(Provider::Google, "locate the Compute Engine zone"))?;
    zone.region
        .as_deref()
        .and_then(|url| url.rsplit('/').next())
        .filter(|region| !region.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| sdk(Provider::Google, "locate the Compute Engine region")(spec.zone.as_str()))
}

async fn describe_disk(spec: &Compute, credential: Credentials, held: Disk) -> Result<Resource, VendorsError> {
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
    let mut observed = describe(held.name, held.id, held.status == Some(disk::Status::Ready), Details::Disk { bytes, attached })?;
    observed.owner = owner;
    Ok(observed)
}

fn describe(name: Option<String>, id: Option<u64>, ready: bool, details: Details) -> Result<Resource, VendorsError> {
    let (name, id) = name.zip(id).ok_or_else(|| sdk(Provider::Google, "observe the Compute Engine asset")("the response omitted its name or numeric ID"))?;
    Ok(resource(&name, &id.to_string(), ready, details))
}

async fn attachments(spec: &Compute, credential: Credentials, users: Vec<String>, selected: impl Fn(&Instance) -> Option<&str>) -> Result<Vec<Attachment>, VendorsError> {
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
    try_join_all(users.into_iter().map(async |(machine, zone)| {
        let found = optional(client.get().set_project(&spec.project).set_zone(zone).set_instance(machine).send().await)?;
        let interface = found.as_ref().and_then(&selected).map(str::to_owned);
        Ok(Attachment { machine: machine.to_owned(), interface })
    }))
    .await
}

fn optional<T>(found: Result<T, google_cloud_gax::error::Error>) -> Result<Option<T>, VendorsError> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.http_status_code() == Some(404) => Ok(None),
        Err(error) => Err(sdk(Provider::Google, "observe the Compute Engine asset")(error)),
    }
}

fn numeric(id: &str) -> Result<u64, AllocationError> { id.parse().map_err(sdk(Provider::Google, "decode the Compute Engine immutable ID")).map_err(AllocationError::Rejected) }

fn zonal(id: &str, operation: Option<Operation>, immutable: Option<u64>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let native = operation.map(|operation| google::receipt(id.to_owned(), operation, immutable, attempt).map(lifecycle::Receipt::Google)).transpose()?;
    Ok(Receipt { id: Some(id.to_owned()), native })
}

fn scoped(id: String, operation: Operation, region: Option<String>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let native = google::receipt(id.clone(), operation, None, attempt)?.operation.map(|operation| lifecycle::Receipt::GoogleResource { operation, region });
    Ok(Receipt { id: Some(id), native })
}
