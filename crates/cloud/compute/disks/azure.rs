use core::num::NonZero;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::{Attachment, Disk, DiskProvider, gibibytes};
use crate::machines::Instance;
use crate::machines::azure::{PROVIDER, ResourceGroup, ResourceType, refused, tagged_owner};
use crate::resource::{Identity, Lookup, Observation, Scope, Submission, is_same};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedDisk {
    unique_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    #[serde(rename = "diskSizeGB")]
    disk_size_gb: Option<u64>,
}

struct Managed {
    gibibytes: Option<u64>,
    zones: Vec<String>,
    users: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl DiskProvider for ResourceGroup {
    async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> {
        let source = match snapshot {
            Some(source) => {
                let found = self.snapshot(None, Lookup::Id(&source.id)).await?;
                let is_unchanged = found.is_some_and(|found| found.ready && is_same(PROVIDER, &found.identity.immutable, &source.immutable));
                is_unchanged.ok_or_else(|| refused(&source.id, "the source snapshot changed or is still being created"))?;
                json!({ "createOption": "Copy", "sourceResourceId": source.id })
            }
            None => json!({ "createOption": "Empty" }),
        };
        let properties = json!({ "diskSizeGB": gibibytes(PROVIDER, bytes)?, "creationData": source, "publicNetworkAccess": "Disabled" });
        self.create_resource(ResourceType::DISKS, owner, &json!({ "zones": self.zones(), "properties": properties })).await
    }

    async fn adopt(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.mark(ResourceType::DISKS, &disk.identity.id, owner).await.map(|()| None) }

    async fn grow(&self, disk: &Observation<Disk>, bytes: NonZero<u64>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(ResourceType::DISKS, Method::Patch, disk, request, Some(&json!({ "properties": { "diskSizeGB": gibibytes(PROVIDER, bytes)? } }))).await
    }

    async fn attach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, interface: Option<&str>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let unit = interface.map(str::parse::<u32>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the logical unit number"))?;
        let mut settings = json!({ "diskId": disk.identity.id, "deleteOption": "Detach" });
        if let (Some(unit), Some(fields)) = (unit, settings.as_object_mut()) {
            fields.insert("lun".to_owned(), unit.into());
        }
        self.command(&machine.identity.id, "attachDetachDataDisks", request, Some(&json!({ "dataDisksToAttach": [settings] }))).await
    }

    async fn detach(&self, disk: &Observation<Disk>, held: &Attachment, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.command(&held.machine, "attachDetachDataDisks", request, Some(&json!({ "dataDisksToDetach": [{ "diskId": disk.identity.id }] }))).await
    }

    async fn delete(&self, disk: &Observation<Disk>, request: Uuid) -> Result<Option<Operation>, ProviderError> { self.change(ResourceType::DISKS, Method::Delete, disk, request, None).await }

    async fn snapshot(&self, _: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> {
        self.managed(ResourceType::SNAPSHOTS, lookup).await.map(|found| found.map(|(found, _)| found))
    }

    async fn create_snapshot(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let source = json!({ "createOption": "Copy", "sourceResourceId": disk.identity.id });
        let properties = json!({ "creationData": source, "networkAccessPolicy": "DenyAll", "publicNetworkAccess": "Disabled" });
        self.create_resource(ResourceType::SNAPSHOTS, owner, &json!({ "properties": properties })).await
    }

    async fn delete_snapshot(&self, snapshot: &Observation<()>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.change(ResourceType::SNAPSHOTS, Method::Delete, snapshot, request, None).await
    }
}

impl ResourceGroup {
    async fn managed(&self, kind: ResourceType, lookup: Lookup<'_>) -> Result<Option<(Observation<()>, Managed)>, ProviderError> {
        let Some((id, native)) = self.find::<ManagedDisk>(kind, lookup).await? else { return Ok(None) };
        let owner = tagged_owner(&native);
        let disk = native.properties.ok_or_else(|| ProviderError::incomplete(PROVIDER, &id))?;
        let immutable = disk.unique_id.ok_or_else(|| ProviderError::incomplete(PROVIDER, &id))?;
        let found = Observation { revision: native.etag, ..Observation::new(id, immutable, owner, disk.provisioning_state == Some(PollerStatus::Succeeded), ()) };
        Ok(Some((found, Managed { gibibytes: disk.disk_size_gb, zones: native.zones, users: native.managed_by.into_iter().chain(native.managed_by_extended).collect() })))
    }

    pub(crate) async fn read_disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        let Some((found, Managed { gibibytes, zones, users })) = self.managed(ResourceType::DISKS, lookup).await? else { return Ok(None) };
        self.location.zone.as_ref().is_none_or(|zone| zones.contains(zone)).ok_or_else(|| refused(lookup, "the disk is in another zone"))?;
        let attached = join_all(users.into_iter().unique_by(|machine| machine.to_ascii_lowercase()).map(async |machine| {
            let holder = self.instance(Lookup::Id(&machine)).await?;
            let held = holder.and_then(|holder| holder.observed.disks.into_iter().find(|disk| disk.id.as_deref().is_some_and(|id| is_same(PROVIDER, id, &found.identity.id))));
            Ok(Attachment { machine, interface: held.and_then(|disk| disk.interface) })
        }));
        let attached = attached.await.into_iter().collect::<Result<Vec<_>, ProviderError>>()?;
        Ok(Some(found.map(|()| Disk { bytes: gibibytes.map(|size| ByteSize::gib(size).as_u64()), attached })))
    }
}
