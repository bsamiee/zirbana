use core::cmp::Ordering;
use core::num::NonZero;

use bytesize::ByteSize;
use futures::future::join_all;
use google_cloud_compute_v1::client::Snapshots;
use google_cloud_compute_v1::model::{AttachedDisk, DisksResizeRequest, Instance, Snapshot, ZoneSetLabelsRequest, disk, snapshot};
use google_cloud_compute_v1::{client, model};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::google::{Client, Location, Operation, optional};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Attachment, Disk, Slot, gibibytes};
use crate::machines::MachineIdentity;
use crate::machines::google::{OWNER_LABEL, Zone, has_owner, instances, labelled_owner, numeric, owned, submitted, submitted_in};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Disks {
    client: Client,
    zone: Zone,
}

impl Disks {
    #[must_use]
    pub const fn new(client: Client, zone: Zone) -> Self { Self { client, zone } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> {
        let client = disks(&self.client).await?;
        let get = async |name: &str| optional(client.get().set_project(&self.zone.project).set_zone(&self.zone.name).set_disk(name).send().await, "observe the Compute Engine disk");
        let found = lookup
            .resolve(
                async |name| get(name).await,
                async |owner| {
                    let name = resource_name(owner);
                    recovered(get(&name).await?, &name, owner, |disk| (disk.name.as_deref(), labelled_owner(&disk.labels)))
                },
            )
            .await?;
        match found {
            Some(found) => self.describe(found).await.map(Some),
            None => Ok(None),
        }
    }

    pub(crate) async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let source = match snapshot {
            Some(source) => {
                let found = snapshots(&self.client)
                    .await?
                    .get()
                    .set_project(&self.zone.project)
                    .set_snapshot(&source.id)
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "observe the Compute Engine source snapshot"))?;
                (found.id == Some(numeric(&source.immutable)?) && found.name.as_deref() == Some(source.id.as_str()) && found.status == Some(snapshot::Status::Ready))
                    .ok_or_else(|| ProviderError::configuration(Provider::Google, &source.id, "the source snapshot changed or is still being created"))?;
                Some(format!("projects/{}/global/snapshots/{}", self.zone.project, source.id))
            }
            None => None,
        };
        let name = resource_name(owner);
        let body = model::Disk::new().set_name(&name).set_size_gb(size(bytes)?).set_or_clear_source_snapshot(source).set_labels([(OWNER_LABEL, owner.to_string())]);
        let answer = disks(&self.client)
            .await?
            .insert()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_request_id(owner.to_string())
            .with_idempotency(true)
            .set_body(body)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "create the Compute Engine disk"))
            .map_err(ProviderError::mutation)?;
        submitted_in(&self.zone, &name, None, owner, answer)
    }

    pub(crate) async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Google, "adopt the Compute Engine disk");
        let (id, wanted) = (disk.id.as_str(), owner.to_string());
        let current = self.identified(disk).await?;
        match current.labels.get(OWNER_LABEL) {
            Some(label) if label == &wanted => Ok(Submitted::new(id, None)),
            Some(label) => Err(error(format!("{id} already belongs to {label}"))),
            None => {
                let immutable = current.id;
                let fingerprint = current.label_fingerprint.ok_or_else(|| error(format!("{id} did not report a label fingerprint")))?;
                let labels = current.labels.into_iter().chain([(OWNER_LABEL.to_owned(), wanted)]);
                let answer = disks(&self.client)
                    .await?
                    .set_labels()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_resource(id)
                    .set_request_id(owner.to_string())
                    .with_idempotency(true)
                    .set_body(ZoneSetLabelsRequest::new().set_label_fingerprint(fingerprint).set_labels(labels))
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "adopt the Compute Engine disk"))
                    .map_err(ProviderError::mutation)?;
                submitted_in(&self.zone, id, immutable, owner, answer)
            }
        }
    }

    pub(crate) async fn grow(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = disk.id.as_str();
        let held = self.owned(disk, owner).await?;
        let current = held.size_gb.ok_or_else(|| ProviderError::sdk(Provider::Google, "read the Compute Engine disk size")("the disk omitted its size"))?;
        let size = size(bytes)?;
        match size.cmp(&current) {
            Ordering::Equal => Ok(Submitted::new(id, None)),
            Ordering::Greater => {
                let answer = disks(&self.client)
                    .await?
                    .resize()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_disk(id)
                    .set_request_id(request.to_string())
                    .with_idempotency(true)
                    .set_body(DisksResizeRequest::new().set_size_gb(size))
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "grow the Compute Engine disk"))
                    .map_err(ProviderError::mutation)?;
                submitted_in(&self.zone, id, held.id, request, answer)
            }
            Ordering::Less => Err(ProviderError::sdk(Provider::Google, "grow the Compute Engine disk")(format!("{id} cannot shrink from {current} GiB to {size} GiB"))),
        }
    }

    pub(crate) async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Google, "attach the Compute Engine data disk");
        let requested = match slot {
            Some(Slot::Device(device)) => Some(device.as_str()),
            Some(Slot::Lun(_)) => return Err(error("a Compute Engine attachment uses a device name".to_owned())),
            None => None,
        };
        let client = instances(&self.client).await?;
        let (current, held) = futures::join!(owned(&client, &self.zone, machine), self.owned(disk, owner));
        let current = current?;
        held?;
        let target = self.disk_path(&disk.id);
        let is_source = |attached: &AttachedDisk| attached.source.as_deref().is_some_and(|link| self.zone.path(link) == target);
        let device = requested.or_else(|| current.disks.iter().find(|attached| is_source(attached))?.device_name.as_deref()).unwrap_or(&disk.id);
        let selected = current
            .disks
            .iter()
            .filter(|attached| attached.device_name.as_deref() == Some(device) || is_source(attached))
            .at_most_one()
            .map_err(|_| error(format!("{} has multiple attachments matching {device} or {}", machine.id, disk.id)))?;
        match selected {
            Some(attached) if attached.boot != Some(true) && attached.device_name.as_deref() == Some(device) && is_source(attached) && attached.auto_delete == Some(false) =>
                Ok(Submitted::new(&disk.id, None)),
            Some(_) => Err(error(format!("{} already has a conflicting attachment for {device} or {}", machine.id, disk.id))),
            None => {
                let body = AttachedDisk::new().set_device_name(device).set_source(format!("projects/{}/{target}", self.zone.project)).set_auto_delete(false);
                let answer = client
                    .attach_disk()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_instance(machine.id)
                    .set_request_id(request.to_string())
                    .with_idempotency(true)
                    .set_body(body)
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "attach the Compute Engine data disk"))
                    .map_err(ProviderError::mutation)?;
                submitted_in(&self.zone, &disk.id, current.id, request, answer)
            }
        }
    }

    pub(crate) async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Google, "detach the Compute Engine data disk");
        let client = instances(&self.client).await?;
        let (current, held) = futures::join!(owned(&client, &self.zone, machine), self.owned(disk, owner));
        let current = current?;
        held?;
        let target = self.disk_path(&disk.id);
        let selected = current
            .disks
            .iter()
            .filter(|attached| attached.source.as_deref().is_some_and(|link| self.zone.path(link) == target))
            .at_most_one()
            .map_err(|_| error(format!("{} has multiple attachments of {}", machine.id, disk.id)))?;
        let Some(attached) = selected else { return Ok(Submitted::new(&disk.id, None)) };
        let device = attached
            .device_name
            .as_deref()
            .filter(|device| interface.is_none_or(|expected| expected == *device) && attached.boot != Some(true))
            .ok_or_else(|| error(format!("{} has {} attached as a boot disk or at a different device", machine.id, disk.id)))?;
        let answer = client
            .detach_disk()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_instance(machine.id)
            .set_device_name(device)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "detach the Compute Engine data disk"))
            .map_err(ProviderError::mutation)?;
        submitted_in(&self.zone, &disk.id, current.id, request, answer)
    }

    pub(crate) async fn delete(&self, disk: &Identity, _owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let answer = disks(&self.client)
            .await?
            .delete()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_disk(&disk.id)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "delete the Compute Engine disk"))
            .map_err(ProviderError::mutation)?;
        submitted_in(&self.zone, &disk.id, Some(numeric(&disk.immutable)?), request, answer)
    }

    pub(crate) async fn read_snapshot(&self, _disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> {
        let client = snapshots(&self.client).await?;
        let get = async |name: &str| optional(client.get().set_project(&self.zone.project).set_snapshot(name).send().await, "observe the Compute Engine snapshot");
        let found = lookup
            .resolve(
                async |name| get(name).await,
                async |owner| {
                    let name = resource_name(owner);
                    recovered(get(&name).await?, &name, owner, |snapshot| (snapshot.name.as_deref(), labelled_owner(&snapshot.labels)))
                },
            )
            .await?;
        found.map(|held| found_as(held.name, held.id, labelled_owner(&held.labels), held.status == Some(snapshot::Status::Ready), ())).transpose()
    }

    pub(crate) async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        self.owned(disk, disk_owner).await?;
        let name = resource_name(owner);
        let source = format!("projects/{}/{}", self.zone.project, self.disk_path(&disk.id));
        let answer = snapshots(&self.client)
            .await?
            .insert()
            .set_project(&self.zone.project)
            .set_request_id(owner.to_string())
            .with_idempotency(true)
            .set_body(Snapshot::new().set_name(&name).set_source_disk(source).set_labels([(OWNER_LABEL, owner.to_string())]))
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "start the Compute Engine disk snapshot"))
            .map_err(ProviderError::mutation)?;
        submitted(&self.zone.project, Location::Global, &name, None, owner, answer)
    }

    pub(crate) async fn delete_snapshot(&self, snapshot: &Identity, _owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let answer = snapshots(&self.client)
            .await?
            .delete()
            .set_project(&self.zone.project)
            .set_snapshot(&snapshot.id)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "delete the Compute Engine snapshot"))
            .map_err(ProviderError::mutation)?;
        submitted(&self.zone.project, Location::Global, &snapshot.id, Some(numeric(&snapshot.immutable)?), request, answer)
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }

    async fn identified(&self, disk: &Identity) -> Result<model::Disk, ProviderError> {
        let found = disks(&self.client)
            .await?
            .get()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_disk(&disk.id)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "observe the Compute Engine disk"))?;
        (found.id == Some(numeric(&disk.immutable)?) && found.name.as_deref() == Some(disk.id.as_str()))
            .then_some(found)
            .ok_or_else(|| ProviderError::sdk(Provider::Google, "identify the Compute Engine disk")(format!("{} no longer identifies disk {}", disk.id, disk.immutable)))
    }

    async fn owned(&self, disk: &Identity, owner: Option<Uuid>) -> Result<model::Disk, ProviderError> {
        let found = self.identified(disk).await?;
        has_owner(&found.labels, owner).then_some(found).ok_or_else(|| ProviderError::configuration(Provider::Google, &disk.id, "the disk has another owner"))
    }

    async fn describe(&self, held: model::Disk) -> Result<Found<Disk>, ProviderError> {
        let bytes = held
            .size_gb
            .and_then(|gib| u64::try_from(gib).ok())
            .map(|gib| ByteSize::gib(gib).as_u64())
            .ok_or_else(|| ProviderError::sdk(Provider::Google, "read the Compute Engine disk size")("the disk has no usable size"))?;
        let attached = attachments(&self.client, &self.zone, &held.users, |instance| {
            let link = held.self_link.as_deref()?;
            instance.disks.iter().find(|disk| disk.source.as_deref().is_some_and(|source| self.zone.path(source) == self.zone.path(link)))?.device_name.as_deref()
        })
        .await?;
        found_as(held.name, held.id, labelled_owner(&held.labels), held.status == Some(disk::Status::Ready), Disk { bytes: Some(bytes), attached })
    }

    fn disk_path(&self, name: &str) -> String { format!("zones/{}/disks/{name}", self.zone.name) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn disks(client: &Client) -> Result<client::Disks, ProviderError> { client.open(async |credentials| client::Disks::builder().with_credentials(credentials).build().await).await }

async fn snapshots(client: &Client) -> Result<Snapshots, ProviderError> { client.open(async |credentials| Snapshots::builder().with_credentials(credentials).build().await).await }

pub(crate) async fn attachments(client: &Client, zone: &Zone, users: &[String], interface: impl Fn(&Instance) -> Option<&str>) -> Result<Vec<Attachment>, ProviderError> {
    let machines = users
        .iter()
        .map(|user| match zone.path(user).split('/').collect_tuple() {
            Some(("zones", place, "instances", machine)) if !place.is_empty() && !machine.is_empty() => Ok((machine, place)),
            _ => Err(ProviderError::sdk(Provider::Google, "resolve the Compute Engine attachment")(format!("unsupported attachment target {user}"))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    join_all(machines.into_iter().map(async |(machine, place)| {
        let found = instances(client).await?.get().set_project(&zone.project).set_zone(place).set_instance(machine).send().await;
        let found = optional(found, "observe the attached Compute Engine instance")?;
        Ok(Attachment { machine: machine.to_owned(), interface: found.as_ref().and_then(&interface).map(str::to_owned) })
    }))
    .await
    .into_iter()
    .collect()
}

pub(crate) fn resource_name(owner: Uuid) -> String { format!("resource-{}", owner.simple()) }

pub(crate) fn recovered<T>(found: Option<T>, name: &str, owner: Uuid, identity: impl FnOnce(&T) -> (Option<&str>, Option<Uuid>)) -> Result<Option<T>, ProviderError> {
    found
        .map(|found| {
            (identity(&found) == (Some(name), Some(owner))).then_some(found).ok_or_else(|| ProviderError::configuration(Provider::Google, name, "the resource with the derived name has another owner"))
        })
        .transpose()
}

pub(crate) fn found_as<T>(name: Option<String>, id: Option<u64>, owner: Option<Uuid>, ready: bool, observed: T) -> Result<Found<T>, ProviderError> {
    let (name, id) = name.zip(id).ok_or_else(|| ProviderError::sdk(Provider::Google, "observe the Compute Engine resource")("the response omitted its name or numeric ID"))?;
    Ok(Found::new(&name, &id.to_string(), owner, ready, observed))
}

fn size(bytes: NonZero<u64>) -> Result<i64, ProviderError> { gibibytes(Provider::Google, bytes).map(|size| NonZero::<i64>::from(size).get()) }
