use core::num::NonZero;

use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, RegionDisksResizeRequest, disks, image, instances, region_disks, snapshot};
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{self, Native, Path, last, marks, resource_path};
use zirbana_accounts::google::{Mutation, PROVIDER, Project};
use zirbana_accounts::{Kind, Location, Observation, Operation, ProviderError, Refusal, Submission, gone};

use super::{Capabilities, Change, Disk, Image, ImageRequest, Snapshot, bytes};
use crate::attachments::Change::{Attach, Detach};
use crate::attachments::{Attachment, GuestDevice};
use crate::hardware::{DiskKind, architecture};
use crate::machines::Machine;
use crate::machines::google::{Instances, id_from_link, performance};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISKS]

impl Kind<Project> for Disk {
    type Native = model::Disk;
    type Related = Instances;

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
        native.observation(native.condition(), Self { bytes: bytes(native.size_gb), kind, attached: attached.collect(), default_interface: native.name.clone() })
    }

    async fn create(project: &Project, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (kind, iops, throughput) = performance(project.zone()?, request.kind);
        let disk = model::Disk::new()
            .set_size_gb(PROVIDER.gibibytes::<i64>(request.bytes)?)
            .set_or_clear_source_snapshot(request.snapshot.map(|source| format!("projects/{}/global/snapshots/{}", project.id, source.identity.id)))
            .set_or_clear_type(kind)
            .set_or_clear_provisioned_iops(iops)
            .set_or_clear_provisioned_throughput(throughput)
            .set_labels(marks(owner));
        project.insert::<Self, _>(&request, owner, disk).await
    }

    async fn apply(project: &Project, disk: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let (id, path) = (&disk.identity.id, model::Disk::at(project, disk)?);
        match change {
            Change::Grow(bytes) => grow(project, path, PROVIDER.gibibytes(*bytes)?).await,
            Change::Attachment(Attach { to, .. }) => {
                let (instance, is_forced) = (model::Instance::at(project, to.machine)?, !disk.observed.attached.is_empty());
                let body = AttachedDisk::new().set_device_name(to.interface.unwrap_or(path.name)).set_source(source(project, &disk.location, id)?).set_auto_delete(false).set_force_attach(is_forced);
                Machine::current(project, to.machine).await?;
                let call = instances::AttachDiskRequest::new().set_zone(instance.place.name()).set_instance(instance.name).set_force_attach(is_forced);
                call.set_body(body).submit(project).await
            }
            Change::Attachment(Detach { from, .. }) => {
                let held = from.among(&disk.observed.attached).and_then(|held| Some((held, held.interface.as_deref()?)));
                let Some((held, device)) = held else { return Ok(Operation::default()) };
                let instance = model::Instance::path(project, &held.location, &held.machine)?;
                gone(instances::DetachDiskRequest::new().set_zone(instance.place.name()).set_instance(instance.name).set_device_name(device).submit(project).await)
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

impl Kind<Project> for Snapshot {
    type Native = model::Snapshot;

    async fn create(project: &Project, disk: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = model::Snapshot::new().set_source_disk(source(project, &disk.location, &disk.identity.id)?).set_labels(marks(owner));
        project.insert::<Self, _>(&disk, owner, snapshot).await
    }

    fn observe(_: &Project, native: model::Snapshot, (): &()) -> Result<Observation<Self>, ProviderError> {
        let observed = Self {
            bytes: bytes(native.disk_size_gb),
            kind: native.snapshot_type.as_ref().and_then(snapshot::SnapshotType::name).map(str::to_owned),
            source: id_from_link(native.source_disk.as_deref()),
            created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()),
        };
        native.observation(native.condition(), observed)
    }
}

// --- [IMAGES]

impl Kind<Project> for Image {
    type Native = model::Image;

    async fn create(project: &Project, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let ImageRequest { machine, .. } = request;
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref());
        let boot = boot.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("an image needs a persistent boot disk")))?;
        let image = model::Image::new().set_source_disk(source(project, &machine.location, boot)?).set_labels(marks(owner));
        project.insert::<Self, _>(&request, owner, image).await
    }

    fn observe(_: &Project, native: model::Image, (): &()) -> Result<Observation<Self>, ProviderError> {
        let named = native.architecture.as_ref().filter(|arch| **arch != image::Architecture::Unspecified);
        let observed = Self {
            architecture: named.and_then(image::Architecture::name).map(architecture),
            minimum_disk_bytes: bytes(native.disk_size_gb),
            created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()),
        };
        native.observation(native.condition(), observed)
    }
}

fn source(project: &Project, location: &Location, disk: &str) -> Result<String, ProviderError> {
    if disk.contains('/') { Ok(disk.to_owned()) } else { Ok(format!("projects/{}/zones/{}/disks/{disk}", project.id, model::Disk::path(project, location, disk)?.place.name())) }
}
