use core::{future::ready, num::NonZero};

use async_trait::async_trait;
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, RegionDisksResizeRequest, disk, disks, image, instances, region_disks, snapshot};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{self, NAME_PREFIX, Native, Path, current, identified, last, marks, resource_path, zone_of};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Kind, Location, Lookup, Observation, Operation, Ownership, ProviderError, Refusal, Scope, Submission, observed_with};

use super::{Capabilities, Change, Disk, Image, Request, Snapshot, bytes, require_stopped_machine};
use crate::attachments::{Attachment, GuestDevice, Placement};
use crate::hardware::{DiskKind, architecture};
use crate::machines::Machine;
use crate::machines::google::{AttachedInstance, Instances, PROVIDER, id_from_link, performance};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISKS]

#[async_trait]
impl Kind<Project> for Disk {
    type Native = model::Disk;

    const ENDPOINT: &'static str = NAME_PREFIX;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { Capabilities { takes_over_regional_disks: true, .. } }

    async fn observe(project: &Project, native: model::Disk) -> Result<Observation<Self>, ProviderError> {
        let instances = Instances::read(project, native.users.clone()).await?;
        observed(project, &native, &instances)
    }

    fn discover<'scope>(project: &'scope Project, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            project.limits(),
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

    async fn apply(project: &Project, disk: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let path = model::Disk::at(project, disk)?;
        match change {
            Change::Grow(bytes) => grow(project, path, PROVIDER.gibibytes(*bytes)?).await,
            Change::Attach(place) => attach(project, disk, place, false).await,
            Change::ForceAttach(place) => attach(project, disk, place, !disk.observed.attached.is_empty()).await,
            Change::Detach(place) => {
                let (holder, instance) = current::<model::Instance, _>(project, place.machine).await?;
                detach(project, disk, holder, &instance, place.interface).await
            }
            Change::ForceDetach(halted) => {
                let holder = model::Instance::path(project, halted.location(), &halted.server().id)?;
                match halted.confirm(PROVIDER, identified::<model::Instance>(project, holder).await?)? {
                    None => Ok(None),
                    Some(instance) => detach(project, disk, holder, &instance.observed, None).await,
                }
            }
        }
    }
}

async fn grow(project: &Project, path: Path<'_>, gibibytes: i64) -> Result<Option<Operation>, ProviderError> {
    let sent = match path.place {
        compute_engine::Location::Region(region) => {
            let body = RegionDisksResizeRequest::new().set_size_gb(gibibytes);
            region_disks::ResizeRequest::new().set_region(region).set_disk(path.name).set_body(body).submit(project).await
        }
        compute_engine::Location::Zone(zone) => {
            let body = DisksResizeRequest::new().set_size_gb(gibibytes);
            disks::ResizeRequest::new().set_zone(zone).set_disk(path.name).set_body(body).submit(project).await
        }
        compute_engine::Location::Global => Err(ProviderError::incomplete(PROVIDER, path.name)),
    };
    sent.map(Some)
}

async fn attach(project: &Project, disk: &Observation<Disk>, place: &Placement<'_>, is_forced: bool) -> Result<Option<Operation>, ProviderError> {
    let (path, _) = current::<model::Instance, _>(project, place.machine).await?;
    let device = place.interface.map_or_else(|| model::Disk::at(project, disk).map(|path| path.name), Ok)?;
    let body = AttachedDisk::new().set_device_name(device).set_source(source(project, &disk.location, &disk.identity.id)?).set_auto_delete(false).set_force_attach(is_forced);
    let call = instances::AttachDiskRequest::new().set_zone(path.place.name()).set_instance(path.name).set_force_attach(is_forced);
    call.set_body(body).submit(project).await.map(Some)
}

async fn detach(project: &Project, disk: &Observation<Disk>, path: Path<'_>, instance: &model::Instance, interface: Option<&str>) -> Result<Option<Operation>, ProviderError> {
    let link = source(project, &disk.location, &disk.identity.id)?;
    let device = device(instance, &link).filter(|device| interface.is_none_or(|slot| slot == *device)).ok_or_else(|| PROVIDER.refuse(&disk.identity.id, Refusal::Replaced))?;
    instances::DetachDiskRequest::new().set_zone(path.place.name()).set_instance(path.name).set_device_name(device).submit(project).await.map(Some)
}

fn device<'machine>(instance: &'machine model::Instance, link: &str) -> Option<&'machine str> {
    instance.disks.iter().find(|disk| disk.source.as_deref().map(resource_path) == Some(link))?.device_name.as_deref()
}

fn observed(project: &Project, native: &model::Disk, instances: &Instances) -> Result<Observation<Disk>, ProviderError> {
    let link = native.self_link.as_deref().map(resource_path);
    let guest = |name: &String| GuestDevice { links: vec![format!("/dev/disk/by-id/google-{name}").into()], .. };
    let attachment = |AttachedInstance { machine, location, instance }: AttachedInstance<'_>| {
        let interface = instance.and_then(|instance| device(instance, link?)).map(str::to_owned);
        let device = interface.as_ref().map(guest);
        Attachment { machine, location, interface, device }
    };
    let attached = instances.attached(project, &native.users).map(attachment).collect();
    let count = |value: Option<i64>| value?.try_into().ok().and_then(NonZero::new);
    let kind = last(native.r#type.as_deref()).map(|kind| DiskKind { name: kind, iops: count(native.provisioned_iops), throughput: count(native.provisioned_throughput) });
    let observation = native.observation(native.status == Some(disk::Status::Ready), Disk { bytes: bytes(native.size_gb), kind, attached, default_interface: native.name.clone() })?;
    Ok(Observation {
        location: Location { region: observation.location.region.or_else(|| last(native.region.as_deref())), ..observation.location },
        failure: (native.status == Some(disk::Status::Failed)).then(|| "creating the Compute Engine disk failed".to_owned()),
        ..observation
    })
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = model::Snapshot;

    const ENDPOINT: &'static str = NAME_PREFIX;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = model::Snapshot::new().set_source_disk(source(project, &disk.location, &disk.identity.id)?).set_labels(marks(owner));
        project.insert::<Self, _>(&disk, owner, snapshot).await
    }

    async fn observe(_: &Project, native: model::Snapshot) -> Result<Observation<Self>, ProviderError> {
        let kind = native.snapshot_type.as_ref().and_then(snapshot::SnapshotType::name).map(str::to_owned);
        let observed =
            Self { bytes: bytes(native.disk_size_gb), kind, source: id_from_link(native.source_disk.as_deref()), created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()) };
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
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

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
