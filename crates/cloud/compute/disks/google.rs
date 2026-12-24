use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use futures::{FutureExt, StreamExt, TryStreamExt};
use google_cloud_compute_v1::client::{Disks, Instances, Snapshots};
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, GlobalSetLabelsRequest, ZoneSetLabelsRequest, disk, disks_scoped_list, snapshot};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::Location as Place;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, gibibytes};
use crate::machines::google::{PROVIDER, last, listed, marked, marks, named, placed, submit, within, zone_of};

// --- [DISKS] ---------------------------------------------------------------------------

#[async_trait]
impl Supplier<Disk> for Project {
    fn list(&self) -> Discovery<'_, Disk> { disks(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        match &self.location().zone {
            Some(zone) => match native(self, zone, &lookup.name("resource")).await? {
                Some(found) => observe(self, found).await.map(Some),
                None => Ok(None),
            },
            None => lookup.select(PROVIDER, disks(self, Some(&lookup.name("resource")))).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let zone = zone_of(self, self.location())?;
        if let Some(source) = request.snapshot {
            let found = Supplier::<Snapshot>::find(self, Lookup::Id(&source.id)).await?;
            found.is_some_and(|found| found.ready && found.identity == *source).ok_or_else(|| PROVIDER.refuse(&source.id, "the source snapshot changed or is still being created"))?;
        }
        let name = Lookup::Owner(owner).name("resource").into_owned();
        let kind = request.kind;
        let body = model::Disk::new()
            .set_name(&name)
            .set_size_gb(gibibytes::<i64>(PROVIDER, request.bytes)?)
            .set_or_clear_source_snapshot(request.snapshot.map(|source| format!("projects/{}/global/snapshots/{}", self.id, source.id)))
            .set_or_clear_type(kind.map(|kind| format!("zones/{zone}/diskTypes/{}", kind.name)))
            .set_or_clear_provisioned_iops(kind.and_then(|kind| kind.iops).map(|count| NonZero::<i64>::from(count).get()))
            .set_or_clear_provisioned_throughput(kind.and_then(|kind| kind.throughput).map(|count| NonZero::<i64>::from(count).get()))
            .set_labels(marks(owner));
        let call = self.client.open(Disks::builder()).await?.insert().set_zone(zone).set_body(body);
        let operation = submit!(self, Place::Zone(zone.to_owned()), call, owner, "create the Compute Engine disk")?;
        Ok(Submission::new(name, operation))
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (zone, id) = (zone_of(self, &found.location)?, &found.identity.id);
        let held =
            native(self, zone, id).await?.filter(|held| held.id.map(|number| number.to_string()).as_ref() == Some(&found.identity.immutable)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))?;
        let body = ZoneSetLabelsRequest::new().set_or_clear_label_fingerprint(held.label_fingerprint).set_labels(held.labels.into_iter().chain(marks(owner)));
        let call = self.client.open(Disks::builder()).await?.set_labels().set_zone(zone).set_resource(id).set_body(body);
        submit!(self, Place::Zone(zone.to_owned()), call, owner, "label the Compute Engine disk with its owner").map(Some)
    }

    async fn apply(&self, found: &Observation<Disk>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (zone, id) = (zone_of(self, &found.location)?, &found.identity.id);
        let place = Place::Zone(zone.to_owned());
        match change {
            Change::Grow(bytes) => {
                let body = DisksResizeRequest::new().set_size_gb(gibibytes::<i64>(PROVIDER, *bytes)?);
                submit!(self, place, self.client.open(Disks::builder()).await?.resize().set_zone(zone).set_disk(id).set_body(body), request, "grow the Compute Engine disk")
            }
            Change::Attach(holder) => {
                let source = format!("projects/{}/zones/{zone}/disks/{id}", self.id);
                let body = AttachedDisk::new().set_device_name(holder.interface.unwrap_or(id)).set_source(source).set_auto_delete(false);
                let call = self.client.open(Instances::builder()).await?.attach_disk().set_zone(zone).set_instance(&holder.machine.identity.id).set_body(body);
                submit!(self, place, call, request, "attach the Compute Engine disk")
            }
            Change::Detach(holder) => {
                let held = holder.machine.observed.disks.iter().find(|attached| attached.id.as_deref() == Some(id.as_str()));
                let device = held.and_then(|held| held.interface.as_deref()).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("the machine no longer reports the disk")))?;
                let call = self.client.open(Instances::builder()).await?.detach_disk().set_zone(zone).set_instance(&holder.machine.identity.id).set_device_name(device);
                submit!(self, place, call, request, "detach the Compute Engine disk")
            }
        }
        .map(Some)
    }

    async fn delete(&self, found: &Observation<Disk>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let zone = zone_of(self, &found.location)?;
        let call = self.client.open(Disks::builder()).await?.delete().set_zone(zone).set_disk(&found.identity.id);
        submit!(self, Place::Zone(zone.to_owned()), call, request, "delete the Compute Engine disk").map(Some)
    }
}

async fn native(project: &Project, zone: &str, name: &str) -> Result<Option<model::Disk>, ProviderError> {
    let answer = project.client.open(Disks::builder()).await?.get().set_project(&project.id).set_zone(zone).set_disk(name).send().await;
    optional(answer, "read the Compute Engine disk")
}

fn disks<'scope>(project: &'scope Project, name: Option<&str>) -> Discovery<'scope, Disk> {
    let filter = name.map(|name| format!("name = {name:?}"));
    let pages = async move {
        let client = project.client.open(Disks::builder()).await?;
        let request = client.aggregated_list().set_project(&project.id).set_or_clear_filter(filter);
        Ok::<_, ProviderError>(listed(
            items(request.by_item()),
            |held| {
                let warning = held.warning.filter(|warning| warning.code != Some(disks_scoped_list::warning::Code::NoResultsOnPage));
                (held.disks, warning.and_then(|warning| warning.message))
            },
            move |native| observe(project, native),
        ))
    };
    pages.into_stream().try_flatten().boxed()
}

async fn observe(project: &Project, native: model::Disk) -> Result<Observation<Disk>, ProviderError> {
    let (name, immutable) = named(native.name.as_ref(), native.id)?;
    let link = native.self_link.as_deref().map(|link| within(project, link));
    let attached = attachments(project, &native.users, |instance| instance.disks.iter().find(|disk| disk.source.as_deref().map(|source| within(project, source)) == link)?.device_name.clone()).await?;
    let count = |value: Option<i64>| value?.try_into().ok().and_then(NonZero::new);
    let kind = last(native.r#type.as_deref()).map(|kind| DiskKind { name: kind, iops: count(native.provisioned_iops), throughput: count(native.provisioned_throughput) });
    Ok(Observation {
        name: Some(name.clone()),
        location: placed(native.zone.as_deref()),
        failure: (native.status == Some(disk::Status::Failed)).then(|| "creating the Compute Engine disk failed".to_owned()),
        ..Observation::new(name, immutable, marked(&native.labels), native.status == Some(disk::Status::Ready), Disk { bytes: bytes(native.size_gb), kind, attached })
    })
}

pub(crate) async fn attachments(project: &Project, users: &[String], interface: impl Fn(&model::Instance) -> Option<String>) -> Result<Vec<Attachment>, ProviderError> {
    let machines = users.iter().map(|user| match within(project, user).split('/').collect_tuple() {
        Some(("zones", zone, "instances", machine)) => Ok((zone, machine)),
        _ => Err(within(project, user)),
    });
    let held = machines.map(async |user| match user {
        Ok((zone, machine)) => {
            let found = crate::machines::google::native(project, zone, machine).await?;
            Ok(Attachment { machine: machine.to_owned(), interface: found.as_ref().and_then(&interface) })
        }
        Err(user) => Ok(Attachment { machine: user.to_owned(), interface: None }),
    });
    join_all(held).await.into_iter().collect()
}

// --- [SNAPSHOTS] -----------------------------------------------------------------------

#[async_trait]
impl Supplier<Snapshot> for Project {
    fn list(&self) -> Discovery<'_, Snapshot> {
        let rows = async move {
            let client = self.client.open(Snapshots::builder()).await?;
            Ok::<_, ProviderError>(items(client.list().set_project(&self.id).by_item()).map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine snapshots")))
        };
        rows.into_stream().try_flatten().and_then(|native| ready(observe_snapshot(self, native))).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Snapshot>>, ProviderError> {
        let answer = self.client.open(Snapshots::builder()).await?.get().set_project(&self.id).set_snapshot(lookup.name("resource")).send().await;
        optional(answer, "read the Compute Engine snapshot")?.map(|native| observe_snapshot(self, native)).transpose()
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = Lookup::Owner(owner).name("resource").into_owned();
        let source = format!("projects/{}/zones/{}/disks/{}", self.id, zone_of(self, &disk.location)?, disk.identity.id);
        let body = model::Snapshot::new().set_name(&name).set_source_disk(source).set_labels(marks(owner));
        let operation = submit!(self, Place::Global, self.client.open(Snapshots::builder()).await?.insert().set_body(body), owner, "start the Compute Engine snapshot")?;
        Ok(Submission::new(name, operation))
    }

    async fn mark(&self, found: &Observation<Snapshot>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (client, id) = (self.client.open(Snapshots::builder()).await?, &found.identity.id);
        let held = optional(client.get().set_project(&self.id).set_snapshot(id).send().await, "read the Compute Engine snapshot")?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let body = GlobalSetLabelsRequest::new().set_or_clear_label_fingerprint(held.label_fingerprint).set_labels(held.labels.into_iter().chain(marks(owner)));
        submit!(self, Place::Global, client.set_labels().set_resource(id).set_body(body), "label the Compute Engine snapshot with its owner").map(Some)
    }

    async fn delete(&self, found: &Observation<Snapshot>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = self.client.open(Snapshots::builder()).await?.delete().set_snapshot(&found.identity.id);
        submit!(self, Place::Global, call, request, "delete the Compute Engine snapshot").map(Some)
    }
}

fn observe_snapshot(project: &Project, native: model::Snapshot) -> Result<Observation<Snapshot>, ProviderError> {
    let (name, immutable) = named(native.name.as_ref(), native.id)?;
    let observed = Snapshot {
        bytes: bytes(native.disk_size_gb),
        source: native.source_disk.as_deref().map(|link| within(project, link)).and_then(|path| last(Some(path))),
        created_at: native.creation_timestamp.and_then(|at| at.parse().ok()),
    };
    Ok(Observation {
        name: Some(name.clone()),
        failure: (native.status == Some(snapshot::Status::Failed)).then(|| "taking the Compute Engine snapshot failed".to_owned()),
        ..Observation::new(name, immutable, marked(&native.labels), native.status == Some(snapshot::Status::Ready), observed)
    })
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn bytes(size: Option<i64>) -> Option<u64> { size?.try_into().ok().map(|size| ByteSize::gib(size).as_u64()) }
