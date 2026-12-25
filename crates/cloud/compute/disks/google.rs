use core::num::NonZero;

use async_trait::async_trait;
use futures::future::join_all;
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, disk, disks, instances, snapshot};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Mutation, Native, Path, last, marks, resource_path, zone_of};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Kind, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, bytes, check_source};
use crate::machines::google::PROVIDER;

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Disk {
    type Native = model::Disk;

    const ENDPOINT: &'static str = "resource";

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_source(project, request.snapshot).await?;
        let (kind, iops, throughput) = performance(zone_of(project, &project.location)?, request.kind);
        let disk = model::Disk::new()
            .set_size_gb(PROVIDER.gibibytes::<i64>(request.bytes)?)
            .set_or_clear_source_snapshot(request.snapshot.map(|source| format!("projects/{}/global/snapshots/{}", project.id, source.id)))
            .set_or_clear_type(kind)
            .set_or_clear_provisioned_iops(iops)
            .set_or_clear_provisioned_throughput(throughput)
            .set_labels(marks(owner));
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), disk).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Path { place, name } = model::Disk::at(project, found)?;
        match change {
            Change::Grow(bytes) => {
                let body = DisksResizeRequest::new().set_size_gb(PROVIDER.gibibytes::<i64>(*bytes)?);
                disks::ResizeRequest::new().set_zone(place).set_disk(name).set_body(body).submit(project).await
            }
            Change::Attach(holder) => {
                let body = AttachedDisk::new().set_device_name(holder.interface.unwrap_or(name)).set_source(source(project, place, name)).set_auto_delete(false);
                instances::AttachDiskRequest::new().set_zone(place).set_instance(&holder.machine.identity.id).set_body(body).submit(project).await
            }
            Change::Detach(holder) => {
                let held = holder.machine.observed.disks.iter().find(|attached| attached.id.as_deref() == Some(name));
                let device = held.and_then(|held| held.interface.as_deref()).ok_or_else(|| PROVIDER.refuse(name, Refusal::State("the machine no longer reports the disk")))?;
                instances::DetachDiskRequest::new().set_zone(place).set_instance(&holder.machine.identity.id).set_device_name(device).submit(project).await
            }
        }
        .map(Some)
    }

    async fn observe(project: &Project, native: model::Disk) -> Result<Observation<Self>, ProviderError> {
        let link = native.self_link.as_deref().map(|link| within(project, link));
        let holds = |instance: &model::Instance| instance.disks.iter().find(|disk| disk.source.as_deref().map(|source| within(project, source)) == link)?.device_name.clone();
        let attached = attachments(project, &native.users, holds).await?;
        let count = |value: Option<i64>| value?.try_into().ok().and_then(NonZero::new);
        let kind = last(native.r#type.as_deref()).map(|kind| DiskKind { name: kind, iops: count(native.provisioned_iops), throughput: count(native.provisioned_throughput) });
        Ok(Observation {
            failure: (native.status == Some(disk::Status::Failed)).then(|| "creating the Compute Engine disk failed".to_owned()),
            ..native.observation(native.status == Some(disk::Status::Ready), Self { bytes: bytes(native.size_gb), kind, attached })?
        })
    }
}

pub(crate) fn performance(zone: &str, kind: Option<&DiskKind>) -> (Option<String>, Option<i64>, Option<i64>) {
    let count = |rate: Option<NonZero<u32>>| rate.map(|rate| rate.get().into());
    (kind.map(|kind| format!("zones/{zone}/diskTypes/{}", kind.name)), count(kind.and_then(|kind| kind.iops)), count(kind.and_then(|kind| kind.throughput)))
}

pub(crate) async fn attachments(project: &Project, users: &[String], interface: impl Fn(&model::Instance) -> Option<String>) -> Result<Vec<Attachment>, ProviderError> {
    let held = users.iter().map(|user| within(project, user)).map(async |user| match user.split('/').collect_tuple() {
        Some(("zones", place, "instances", name)) => {
            let found = model::Instance::read(project, Path { place, name }).await?;
            Ok(Attachment { machine: name.to_owned(), interface: found.as_ref().and_then(&interface) })
        }
        _ => Ok(Attachment { machine: user.to_owned(), interface: None }),
    });
    join_all(held).await.into_iter().collect()
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = model::Snapshot;

    const ENDPOINT: &'static str = "resource";

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = model::Snapshot::new().set_source_disk(source(project, zone_of(project, &disk.location)?, &disk.identity.id)).set_labels(marks(owner));
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), snapshot).await
    }

    async fn observe(_: &Project, native: model::Snapshot) -> Result<Observation<Self>, ProviderError> {
        let observed = Self { bytes: bytes(native.disk_size_gb), source: last(native.source_disk.as_deref()), created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()) };
        Ok(Observation {
            failure: (native.status == Some(snapshot::Status::Failed)).then(|| "taking the Compute Engine snapshot failed".to_owned()),
            ..native.observation(native.status == Some(snapshot::Status::Ready), observed)?
        })
    }
}

pub(crate) fn source(project: &Project, zone: &str, disk: &str) -> String { format!("projects/{}/zones/{zone}/disks/{disk}", project.id) }

fn within<'link>(project: &Project, link: &'link str) -> &'link str {
    let path = resource_path(link);
    path.strip_prefix("projects/").and_then(|path| path.split_once('/')).filter(|(owner, _)| *owner == project.id).map_or(path, |(_, path)| path)
}
