use core::num::NonZero;

use async_trait::async_trait;
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, RegionDisksResizeRequest, disk, disks, image, instances, region_disks, snapshot};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{self, NAME_PREFIX, Native, Path, last, marks, resource_path, zone_of};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Location, Observation, Operation, Ownership, ProviderError, Refusal, Submission};

use super::{Capabilities, Change, Disk, Image, Request, Snapshot, bytes, check_stopped, slot};
use crate::attachments::{self, Attachment, GuestDevice};
use crate::hardware::{DiskKind, architecture};
use crate::machines::Machine;
use crate::machines::google::{Instances, PROVIDER, id_from_link, performance};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISKS]

#[async_trait]
impl Kind<Project> for Disk {
    type Native = model::Disk;
    type Related = Instances;

    const ENDPOINT: &'static str = NAME_PREFIX;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { Capabilities { takes_over_regional_disks: true, .. } }

    async fn related(project: &Project, disks: &[model::Disk]) -> Result<Instances, ProviderError> { Instances::read(project, disks.iter().flat_map(|disk| &disk.users).cloned().collect()).await }

    fn observe(project: &Project, native: model::Disk, instances: &Instances) -> Result<Observation<Self>, ProviderError> {
        let link = native.self_link.as_deref().map(resource_path);
        let device = |instance: &model::Instance| instance.disks.iter().find(|disk| disk.source.as_deref().map(resource_path) == link)?.device_name.clone();
        let guest = |name: &String| GuestDevice { links: vec![format!("/dev/disk/by-id/google-{name}").into()], .. };
        let attached = instances.attachments(project, &native.users).map(|(attachment, instance)| {
            let interface = instance.filter(|_| link.is_some()).and_then(device);
            let device = interface.as_ref().map(guest);
            Attachment { interface, device, ..attachment }
        });
        let count = |value: Option<i64>| value?.try_into().ok().and_then(NonZero::new);
        let kind = last(native.r#type.as_deref()).map(|kind| DiskKind { name: kind, iops: count(native.provisioned_iops), throughput: count(native.provisioned_throughput) });
        let condition = match native.status {
            Some(disk::Status::Ready) => Condition::Ready,
            Some(disk::Status::Failed) => Condition::Failed("creating the Compute Engine disk failed".to_owned()),
            Some(disk::Status::Deleting) => Condition::Leaving,
            _ => Condition::Pending,
        };
        let observation = native.observation(condition, Self { bytes: bytes(native.size_gb), kind, attached: attached.collect(), default_interface: native.name.clone() })?;
        Ok(Observation { location: Location { region: observation.location.region.or_else(|| last(native.region.as_deref())), ..observation.location }, ..observation })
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

    async fn apply(project: &Project, disk: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, path) = (&disk.identity.id, model::Disk::at(project, disk)?);
        let change = match change {
            Change::Grow(bytes) => return grow(project, path, PROVIDER.gibibytes(*bytes)?).await,
            Change::Attachment(change) => change,
        };
        let Some(server) = change.server(project).await? else { return Ok(Operation::default()) };
        let instance = model::Instance::at(project, &server)?;
        match change {
            attachments::Change::Attach { to, .. } => {
                let (device, is_forced) = (to.interface.unwrap_or(path.name), !disk.observed.attached.is_empty());
                let body = AttachedDisk::new().set_device_name(device).set_source(source(project, &disk.location, id)?).set_auto_delete(false).set_force_attach(is_forced);
                let call = instances::AttachDiskRequest::new().set_zone(instance.place.name()).set_instance(instance.name).set_force_attach(is_forced);
                call.set_body(body).submit(project).await
            }
            attachments::Change::Detach(_) | attachments::Change::Release(_) => {
                let device = slot(&server, id).and_then(|held| held.interface.as_deref()).filter(|device| change.place().interface.is_none_or(|named| named == **device));
                let device = device.ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))?;
                instances::DetachDiskRequest::new().set_zone(instance.place.name()).set_instance(instance.name).set_device_name(device).submit(project).await
            }
        }
    }
}

async fn grow(project: &Project, path: Path<'_>, gibibytes: i64) -> Result<Operation, ProviderError> {
    match path.place {
        compute_engine::Location::Region(region) => {
            let body = RegionDisksResizeRequest::new().set_size_gb(gibibytes);
            region_disks::ResizeRequest::new().set_region(region).set_disk(path.name).set_body(body).submit(project).await
        }
        compute_engine::Location::Zone(zone) => {
            let body = DisksResizeRequest::new().set_size_gb(gibibytes);
            disks::ResizeRequest::new().set_zone(zone).set_disk(path.name).set_body(body).submit(project).await
        }
        compute_engine::Location::Global => Err(ProviderError::incomplete(PROVIDER, path.name)),
    }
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

    fn observe(_: &Project, native: model::Snapshot, (): &()) -> Result<Observation<Self>, ProviderError> {
        let condition = match native.status {
            Some(snapshot::Status::Ready) => Condition::Ready,
            Some(snapshot::Status::Failed) => Condition::Failed("taking the Compute Engine snapshot failed".to_owned()),
            Some(snapshot::Status::Deleting) => Condition::Leaving,
            _ => Condition::Pending,
        };
        let observed = Self {
            bytes: bytes(native.disk_size_gb),
            kind: native.snapshot_type.as_ref().and_then(snapshot::SnapshotType::name).map(str::to_owned),
            source: id_from_link(native.source_disk.as_deref()),
            created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()),
        };
        native.observation(condition, observed)
    }
}

// --- [IMAGES]

#[async_trait]
impl Kind<Project> for Image {
    type Native = model::Image;

    const ENDPOINT: &'static str = NAME_PREFIX;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn check(_: &Project, machine: &&Observation<Machine>) -> Result<(), ProviderError> { check_stopped(machine, PROVIDER) }

    async fn create(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref());
        let boot = boot.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("an image needs a persistent boot disk")))?;
        let image = model::Image::new().set_source_disk(source(project, &machine.location, boot)?).set_labels(marks(owner));
        project.insert::<Self, _>(&machine, owner, image).await
    }

    fn observe(_: &Project, native: model::Image, (): &()) -> Result<Observation<Self>, ProviderError> {
        let condition = match native.status {
            Some(image::Status::Ready) => Condition::Ready,
            Some(image::Status::Failed) => Condition::Failed("capturing the Compute Engine image failed".to_owned()),
            Some(image::Status::Deleting) => Condition::Leaving,
            _ => Condition::Pending,
        };
        let named = native.architecture.as_ref().filter(|arch| **arch != image::Architecture::Unspecified);
        let observed = Self {
            architecture: named.and_then(image::Architecture::name).map(architecture),
            minimum_disk_bytes: bytes(native.disk_size_gb),
            created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()),
        };
        native.observation(condition, observed)
    }
}

fn source(project: &Project, location: &Location, disk: &str) -> Result<String, ProviderError> {
    if disk.contains('/') { Ok(disk.to_owned()) } else { Ok(format!("projects/{}/zones/{}/disks/{disk}", project.id, zone_of(project, location)?)) }
}
