use core::{future::ready, num::NonZero};

use async_trait::async_trait;
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, RegionDisksResizeRequest, disk, disks, image, instances, region_disks, snapshot};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{self, NAME_PREFIX, Native, Path, current, last, marks, resource_path, zone_of};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{Discovery, Kind, Location, Lookup, Observation, Operation, ProviderError, Refusal, Submission, observed_with};

use super::{Attachment, Change, Disk, DiskKind, GuestDevice, Image, Request, Snapshot, bytes, require_stopped_machine};
use crate::machines::google::{Instances, PROVIDER};
use crate::{hardware::architecture, machines::Machine};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISKS]

#[async_trait]
impl Kind<Project> for Disk {
    type Native = model::Disk;

    const ENDPOINT: &'static str = NAME_PREFIX;

    async fn observe(project: &Project, native: model::Disk) -> Result<Observation<Self>, ProviderError> {
        let instances = Instances::read(project, native.users.clone()).await?;
        observed(project, &native, &instances)
    }

    fn discover<'scope>(project: &'scope Project, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            Self::rows(project, lookup),
            |disks| Instances::read(project, disks.iter().flatten().flat_map(|disk| &disk.users).cloned().collect()),
            |native, instances| ready(observed(project, &native, &instances.unwrap_or_default())),
        )
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = request.source(project).await?;
        let (kind, iops, throughput) = performance(zone_of(project, &project.location)?, request.kind);
        let disk = model::Disk::new()
            .set_size_gb(PROVIDER.gibibytes::<i64>(request.bytes)?)
            .set_or_clear_source_snapshot(snapshot.map(|source| format!("projects/{}/global/snapshots/{}", project.id, source.id)))
            .set_or_clear_type(kind)
            .set_or_clear_provisioned_iops(iops)
            .set_or_clear_provisioned_throughput(throughput)
            .set_labels(marks(owner));
        project.insert::<Self, _>(&request, owner, disk).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Path { place, name } = model::Disk::at(project, found)?;
        match change {
            Change::Grow(bytes) => {
                let size = PROVIDER.gibibytes::<i64>(*bytes)?;
                if let compute_engine::Location::Region(region) = place {
                    let body = RegionDisksResizeRequest::new().set_size_gb(size);
                    region_disks::ResizeRequest::new().set_region(region).set_disk(name).set_body(body).submit(project).await
                } else {
                    let body = DisksResizeRequest::new().set_size_gb(size);
                    disks::ResizeRequest::new().set_zone(place.name()).set_disk(name).set_body(body).submit(project).await
                }
            }
            Change::Attach(holder) => {
                let (instance, _) = current::<model::Instance, _>(project, holder.machine).await?;
                let body = AttachedDisk::new().set_device_name(holder.interface.unwrap_or(name)).set_source(source(project, &found.location, &found.identity.id)?).set_auto_delete(false);
                instances::AttachDiskRequest::new().set_zone(instance.place.name()).set_instance(instance.name).set_body(body).submit(project).await
            }
            Change::Detach(holder) => {
                let (instance, machine) = current::<model::Instance, _>(project, holder.machine).await?;
                let link = source(project, &found.location, &found.identity.id)?;
                let device = device(&machine, &link).filter(|device| holder.interface.is_none_or(|slot| slot == *device)).ok_or_else(|| PROVIDER.refuse(name, Refusal::Replaced))?;
                instances::DetachDiskRequest::new().set_zone(instance.place.name()).set_instance(instance.name).set_device_name(device).submit(project).await
            }
        }
        .map(Some)
    }
}

fn device<'machine>(instance: &'machine model::Instance, link: &str) -> Option<&'machine str> {
    instance.disks.iter().find(|held| held.source.as_deref().map(resource_path) == Some(link))?.device_name.as_deref()
}

fn observed(project: &Project, native: &model::Disk, instances: &Instances) -> Result<Observation<Disk>, ProviderError> {
    let link = native.self_link.as_deref().map(resource_path);
    let attached = instances.attachments(project, &native.users, |instance| device(instance, link?).map(str::to_owned));
    let guest = |name: &String| GuestDevice { links: vec![format!("/dev/disk/by-id/google-{name}").into()], .. };
    let attached = attached.into_iter().map(|held| Attachment { device: held.interface.as_ref().map(guest), ..held }).collect();
    let count = |value: Option<i64>| value?.try_into().ok().and_then(NonZero::new);
    let kind = last(native.r#type.as_deref()).map(|kind| DiskKind { name: kind, iops: count(native.provisioned_iops), throughput: count(native.provisioned_throughput) });
    let found = native.observation(native.status == Some(disk::Status::Ready), Disk { bytes: bytes(native.size_gb), kind, attached, default_interface: native.name.clone() })?;
    Ok(Observation {
        location: Location { region: found.location.region.or_else(|| last(native.region.as_deref())), ..found.location },
        failure: (native.status == Some(disk::Status::Failed)).then(|| "creating the Compute Engine disk failed".to_owned()),
        ..found
    })
}

pub(crate) fn id_from_link(link: Option<&str>) -> Option<String> {
    let path = resource_path(link?);
    if path.split('/').any(|part| part == "zones") { last(Some(path)) } else { Some(path.to_owned()) }
}

pub(crate) fn performance(zone: &str, kind: Option<&DiskKind>) -> (Option<String>, Option<i64>, Option<i64>) {
    let count = |rate: Option<NonZero<u32>>| rate.map(|rate| rate.get().into());
    (kind.map(|kind| format!("zones/{zone}/diskTypes/{}", kind.name)), count(kind.and_then(|kind| kind.iops)), count(kind.and_then(|kind| kind.throughput)))
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = model::Snapshot;

    const ENDPOINT: &'static str = NAME_PREFIX;

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = model::Snapshot::new().set_source_disk(source(project, &disk.location, &disk.identity.id)?).set_labels(marks(owner));
        project.insert::<Self, _>(&disk, owner, snapshot).await
    }

    async fn observe(_: &Project, native: model::Snapshot) -> Result<Observation<Self>, ProviderError> {
        let observed = Self { bytes: bytes(native.disk_size_gb), source: id_from_link(native.source_disk.as_deref()), created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()) };
        Ok(Observation {
            failure: (native.status == Some(snapshot::Status::Failed)).then(|| "taking the Compute Engine snapshot failed".to_owned()),
            ..native.observation(native.status == Some(snapshot::Status::Ready), observed)?
        })
    }
}

// --- [IMAGES]

#[async_trait]
impl Kind<Project> for Image {
    type Native = model::Image;

    const ENDPOINT: &'static str = NAME_PREFIX;

    async fn create(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        require_stopped_machine(machine, PROVIDER)?;
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref());
        let boot = boot.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("an image needs a persistent boot disk")))?;
        let image = model::Image::new().set_source_disk(source(project, &machine.location, boot)?).set_labels(marks(owner));
        project.insert::<Self, _>(&machine, owner, image).await
    }

    async fn observe(_: &Project, native: model::Image) -> Result<Observation<Self>, ProviderError> {
        let named = native.architecture.as_ref().filter(|arch| **arch != image::Architecture::Unspecified);
        let observed = Self {
            architecture: named.and_then(image::Architecture::name).map(architecture),
            minimum_disk_bytes: bytes(native.disk_size_gb),
            created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()),
        };
        Ok(Observation {
            failure: (native.status == Some(image::Status::Failed)).then(|| "capturing the Compute Engine image failed".to_owned()),
            ..native.observation(native.status == Some(image::Status::Ready), observed)?
        })
    }
}

fn source(project: &Project, location: &Location, disk: &str) -> Result<String, ProviderError> {
    if disk.contains('/') { Ok(disk.to_owned()) } else { Ok(format!("projects/{}/zones/{}/disks/{disk}", project.id, zone_of(project, location)?)) }
}
