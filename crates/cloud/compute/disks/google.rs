use core::num::NonZero;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use google_cloud_compute_v1::client;
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, ZoneSetLabelsRequest, disk, snapshot};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::Location;
use zirbana_accounts::google::optional;
use zirbana_accounts::{Operation, ProviderError};

use super::{Attachment, Disk, DiskProvider, gibibytes};
use crate::machines::Instance;
use crate::machines::google::{PROVIDER, Zone, found_as, labelled_owner, labels, name_of, owned, refused, submit};
use crate::resource::{Identity, Lookup, Observation, Submission, recorded};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl DiskProvider for Zone {
    async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> {
        if let Some(source) = snapshot {
            let found = DiskProvider::snapshot(self, None, Lookup::Id(&source.id)).await?;
            found.is_some_and(|found| found.ready && found.identity == *source).ok_or_else(|| refused(&source.id, "the source snapshot changed or is still being created"))?;
        }
        let name = name_of("resource", Lookup::Owner(owner));
        let source = snapshot.map(|source| format!("projects/{}/global/snapshots/{}", self.project, source.id));
        let body = model::Disk::new().set_name(&name).set_size_gb(size(bytes)?).set_or_clear_source_snapshot(source).set_labels(labels(owner));
        let operation = submit!(self, self.location(), self.disks().await?.insert().set_zone(&self.name).set_body(body), owner, "create the Compute Engine disk")?;
        Ok(Submission::new(name, operation))
    }

    async fn adopt(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &disk.identity.id;
        let native = self.native_disk(Lookup::Id(id)).await?.ok_or_else(|| refused(id, "it does not exist"))?;
        let identity = found_as(native.name.clone(), native.id, labelled_owner(&native.labels), true, ())?;
        recorded(PROVIDER, Some(identity), (id, &disk.identity.immutable), disk.owner)?;
        let body = ZoneSetLabelsRequest::new().set_or_clear_label_fingerprint(native.label_fingerprint).set_labels(native.labels.into_iter().chain(labels(owner)));
        submit!(self, self.location(), self.disks().await?.set_labels().set_zone(&self.name).set_resource(id).set_body(body), owner, "label the Compute Engine disk with its owner").map(Some)
    }

    async fn grow(&self, disk: &Observation<Disk>, bytes: NonZero<u64>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = DisksResizeRequest::new().set_size_gb(size(bytes)?);
        submit!(self, self.location(), self.disks().await?.resize().set_zone(&self.name).set_disk(&disk.identity.id).set_body(body), request, "grow the Compute Engine disk").map(Some)
    }

    async fn attach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &disk.identity.id;
        let source = format!("projects/{}/zones/{}/disks/{id}", self.project, self.name);
        let body = AttachedDisk::new().set_device_name(interface.unwrap_or(id)).set_source(source).set_auto_delete(false);
        let call = self.instances().await?.attach_disk().set_zone(&self.name).set_instance(&machine.identity.id).set_body(body);
        submit!(self, self.location(), call, request, "attach the Compute Engine disk").map(Some)
    }

    async fn detach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let device = held.interface.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, &disk.identity.id))?;
        machine
            .observed
            .disks
            .iter()
            .any(|attached| attached.interface.as_deref() == Some(device) && attached.id.as_deref() == Some(disk.identity.id.as_str()))
            .ok_or_else(|| refused(device, "the machine reports a different disk at this device"))?;
        let call = self.instances().await?.detach_disk().set_zone(&self.name).set_instance(&held.machine).set_device_name(device);
        submit!(self, self.location(), call, request, "detach the Compute Engine disk").map(Some)
    }

    async fn delete(&self, disk: &Observation<Disk>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        submit!(self, self.location(), self.disks().await?.delete().set_zone(&self.name).set_disk(&disk.identity.id), request, "delete the Compute Engine disk").map(Some)
    }

    async fn snapshot(&self, _: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> {
        let answer = self.snapshots().await?.get().set_project(&self.project).set_snapshot(name_of("resource", lookup)).send().await;
        let found = owned(optional(answer, "read the Compute Engine snapshot")?, lookup, |found: &model::Snapshot| &found.labels)?;
        found.map(|held| found_as(held.name, held.id, labelled_owner(&held.labels), held.status == Some(snapshot::Status::Ready), ())).transpose()
    }

    async fn create_snapshot(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = name_of("resource", Lookup::Owner(owner));
        let source = format!("projects/{}/zones/{}/disks/{}", self.project, self.name, disk.identity.id);
        let body = model::Snapshot::new().set_name(&name).set_source_disk(source).set_labels(labels(owner));
        let operation = submit!(self, Location::Global, self.snapshots().await?.insert().set_body(body), owner, "start the Compute Engine snapshot")?;
        Ok(Submission::new(name, operation))
    }

    async fn delete_snapshot(&self, snapshot: &Observation<()>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        submit!(self, Location::Global, self.snapshots().await?.delete().set_snapshot(&snapshot.identity.id), request, "delete the Compute Engine snapshot").map(Some)
    }
}

impl Zone {
    async fn native_disk(&self, lookup: Lookup<'_>) -> Result<Option<model::Disk>, ProviderError> {
        let answer = self.disks().await?.get().set_project(&self.project).set_zone(&self.name).set_disk(name_of("resource", lookup)).send().await;
        owned(optional(answer, "read the Compute Engine disk")?, lookup, |found| &found.labels)
    }

    pub(crate) async fn read_disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        let Some(held) = self.native_disk(lookup).await? else { return Ok(None) };
        let bytes = held.size_gb.and_then(|size| u64::try_from(size).ok()).map(|size| ByteSize::gib(size).as_u64());
        let link = held.self_link.as_deref().map(|link| self.path(link));
        let attached = self.attachments(&held.users, |instance| instance.disks.iter().find(|disk| disk.source.as_deref().map(|source| self.path(source)) == link)?.device_name.clone()).await?;
        found_as(held.name.clone(), held.id, labelled_owner(&held.labels), held.status == Some(disk::Status::Ready), Disk { bytes, attached }).map(Some)
    }

    pub(crate) async fn attachments(&self, users: &[String], interface: impl Fn(&model::Instance) -> Option<String>) -> Result<Vec<Attachment>, ProviderError> {
        let machines = users.iter().map(|user| match self.path(user).split('/').collect_tuple() {
            Some(("zones", zone, "instances", machine)) => Ok((zone, machine)),
            _ => Err(refused(user, "it uses the resource and is no instance")),
        });
        join_all(machines.map(async |user| {
            let (zone, machine) = user?;
            let answer = self.instances().await?.get().set_project(&self.project).set_zone(zone).set_instance(machine).send().await;
            let found = optional(answer, "read the instance using the resource")?;
            let identity = if zone == self.name { machine.to_owned() } else { format!("zones/{zone}/instances/{machine}") };
            Ok(Attachment { machine: identity, interface: found.as_ref().and_then(&interface) })
        }))
        .await
        .into_iter()
        .collect()
    }

    async fn disks(&self) -> Result<client::Disks, ProviderError> { self.client.open(async |credentials| client::Disks::builder().with_credentials(credentials).build().await).await }

    async fn snapshots(&self) -> Result<client::Snapshots, ProviderError> { self.client.open(async |credentials| client::Snapshots::builder().with_credentials(credentials).build().await).await }
}

fn size(bytes: NonZero<u64>) -> Result<i64, ProviderError> { gibibytes(PROVIDER, bytes).map(|size| size.get().into()) }
