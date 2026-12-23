use core::cmp::Ordering;
use core::num::NonZero;

use azure_core::http::headers::ETAG;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Request, Url};
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{Client, DISK_API, Operation, Resource, Revision, identified_url, resource_url};
use zirbana_accounts::http::parse;
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Attachment, Disk, Slot, gibibytes};
use crate::machines::MachineIdentity;
use crate::machines::azure::{
    DataDisk, Location, OWNER_TAG, VirtualMachine, create_resource, delete_resource, machine_url, omitted, owned, owns, recovered, require_region, same_id, submitted, tagged_owner,
};
use crate::resource::{Found, Identity, Lookup, Submitted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Disks {
    client: Client,
    location: Location,
    resource_group: String,
}

impl Disks {
    #[must_use]
    pub const fn new(client: Client, location: Location, resource_group: String) -> Self { Self { client, location, resource_group } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> {
        let found = lookup.resolve(async |id| self.client.find(&self.url("disks", id)?).await, async |owner| self.recover("disks", owner, |_| true).await).await?;
        match found {
            Some(found) => self.describe(found).await.map(Some),
            None => Ok(None),
        }
    }

    pub(crate) async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let size = size(bytes)?;
        let url = self.owned_url("disks", owner)?;
        let kind = snapshot.map_or("Empty", |_| "Copy");
        if let Some(current) = self.recover("disks", owner, |_| true).await? {
            let properties = current.properties.as_ref();
            let source = properties.and_then(|properties| properties.creation_data.as_ref());
            return (same_id(current.location.as_deref(), Some(&self.location.region))
                && current.zones.iter().eq(self.location.zone.iter())
                && properties.and_then(|properties| properties.disk_size_gb) == Some(size)
                && same_id(source.and_then(|source| source.create_option.as_deref()), Some(kind))
                && same_id(source.and_then(|source| source.source_resource_id.as_deref()), snapshot.map(|snapshot| snapshot.id.as_str())))
            .then(|| recovered(&url))
            .ok_or_else(|| ProviderError::sdk(Provider::Azure, "recover the managed disk")(format!("{} has another region, zone, size or source", url.path())));
        }
        if let Some(snapshot) = snapshot {
            require_identity(&self.client.get(self.url("snapshots", &snapshot.id)?).await?, snapshot)?;
        }
        let mut settings = json!({
            "location": self.location.region,
            "tags": { (OWNER_TAG): owner },
            "properties": { "diskSizeGB": size, "creationData": source(kind, snapshot), "publicNetworkAccess": "Disabled" }
        });
        if let (Some(zone), Some(fields)) = (&self.location.zone, settings.as_object_mut()) {
            fields.insert("zones".to_owned(), json!([zone]));
        }
        create_resource(&self.client, &url, &settings, owner).await
    }

    pub(crate) async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.url("disks", &disk.id)?;
        let (held, etag) = self.inspect(&url, disk).await?;
        let wanted = owner.to_string();
        match held.tag(OWNER_TAG) {
            Some(actual) if actual == wanted => Ok(Submitted::new(&disk.id, None)),
            Some(actual) => Err(ProviderError::sdk(Provider::Azure, "adopt the managed disk")(format!("{} already belongs to {actual}", disk.id))),
            None => {
                let mut tags = held.tags.unwrap_or_default();
                tags.insert(OWNER_TAG.to_owned(), wanted);
                self.patch(&url, disk, etag.as_deref(), &json!({ "tags": tags }), owner).await
            }
        }
    }

    pub(crate) async fn grow(&self, disk: &Identity, bytes: NonZero<u64>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.url("disks", &disk.id)?;
        let (held, etag) = self.inspect_owned(&url, disk, owner).await?;
        let current = held.properties.and_then(|properties| properties.disk_size_gb).ok_or_else(|| ProviderError::sdk(Provider::Azure, "read the managed disk size")(disk.id.clone()))?;
        let size = size(bytes)?;
        match size.cmp(&current) {
            Ordering::Equal => Ok(Submitted::new(&disk.id, None)),
            Ordering::Greater => self.patch(&url, disk, etag.as_deref(), &json!({ "properties": { "diskSizeGB": size } }), request).await,
            Ordering::Less => Err(ProviderError::sdk(Provider::Azure, "grow the managed disk")(format!("{} cannot shrink from {current} GiB to {size} GiB", disk.id))),
        }
    }

    pub(crate) async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        let error = ProviderError::sdk(Provider::Azure, "attach the managed data disk");
        let unit = match slot {
            Some(Slot::Lun(unit)) => Some(logical_unit(*unit)?),
            Some(Slot::Device(_)) => return Err(error("an Azure data disk attachment uses a logical unit number".to_owned())),
            None => None,
        };
        let attached = self.data_disks(disk, machine, owner).await?;
        let holds = |current: &DataDisk| same_id(current.id(), Some(&disk.id));
        match attached.iter().find(|current| holds(current)).or_else(|| attached.iter().find(|current| Some(current.lun) == unit)) {
            Some(current) if holds(current) && unit.is_none_or(|unit| unit == current.lun) && !same_id(current.delete_option.as_deref(), Some("Delete")) => Ok(Submitted::new(&disk.id, None)),
            Some(current) if holds(current) =>
                Err(error(format!("{} already attaches {} at LUN {} with delete option {}", machine.id, disk.id, current.lun, current.delete_option.as_deref().unwrap_or("unspecified")))),
            Some(current) => Err(error(format!("{} already has another attachment at LUN {}", machine.id, current.lun))),
            None => {
                let settings = match unit {
                    Some(unit) => json!({ "diskId": disk.id, "deleteOption": "Detach", "lun": unit }),
                    None => json!({ "diskId": disk.id, "deleteOption": "Detach" }),
                };
                self.change_attachments(disk, machine, &json!({ "dataDisksToAttach": [settings] }), request).await
            }
        }
    }

    pub(crate) async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, request: Uuid) -> Result<Submitted, ProviderError> {
        let unit = interface.map(|unit| unit.parse().map_err(ProviderError::sdk(Provider::Azure, "read the logical unit number")).and_then(logical_unit)).transpose()?;
        match self.data_disks(disk, machine, owner).await?.iter().find(|current| same_id(current.id(), Some(&disk.id))) {
            None => Ok(Submitted::new(&disk.id, None)),
            Some(current) if unit.is_some_and(|unit| unit != current.lun) =>
                Err(ProviderError::sdk(Provider::Azure, "detach the managed data disk")(format!("{} attaches {} at LUN {}, expected {unit:?}", machine.id, disk.id, current.lun))),
            Some(_) => self.change_attachments(disk, machine, &json!({ "dataDisksToDetach": [{ "diskId": disk.id }] }), request).await,
        }
    }

    pub(crate) async fn delete(&self, disk: &Identity, owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.url("disks", &disk.id)?;
        let (held, etag) = self.inspect_owned(&url, disk, Some(owner)).await?;
        (held.managed_by.is_none() && held.managed_by_extended.is_empty()).ok_or_else(|| ProviderError::configuration(Provider::Azure, &disk.id, "the managed disk is attached"))?;
        delete_resource(&self.client, &disk.id, &url, etag.as_deref(), request).await
    }

    pub(crate) async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> {
        let found = lookup
            .resolve(
                async |id| self.client.find(&self.url("snapshots", id)?).await,
                async |owner| match disk {
                    Some(disk) => self.recover("snapshots", owner, |snapshot| snapshot.copies(&disk.id)).await,
                    None => Ok(None),
                },
            )
            .await?;
        found
            .map(|held: Resource<ManagedDisk>| {
                require_region(held.location.as_deref(), &self.location.region)?;
                let properties = held.properties.as_ref().ok_or_else(|| omitted("snapshot properties"))?;
                let immutable = properties.unique_id.as_deref().ok_or_else(|| omitted("snapshot unique ID"))?;
                let id = held.id.as_deref().ok_or_else(|| omitted("snapshot ARM ID"))?;
                Ok(Found::new(id, immutable, tagged_owner(&held), properties.is_ready(), ()))
            })
            .transpose()
    }

    pub(crate) async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.owned_url("snapshots", owner)?;
        match self.recover("snapshots", owner, |snapshot| snapshot.copies(&disk.id)).await? {
            Some(current) => require_region(current.location.as_deref(), &self.location.region).map(|()| recovered(&url)),
            None => {
                self.inspect_owned(&self.url("disks", &disk.id)?, disk, disk_owner).await?;
                let settings = json!({
                    "location": self.location.region,
                    "tags": { (OWNER_TAG): owner },
                    "properties": { "creationData": source("Copy", Some(disk)), "networkAccessPolicy": "DenyAll", "publicNetworkAccess": "Disabled" }
                });
                create_resource(&self.client, &url, &settings, owner).await
            }
        }
    }

    pub(crate) async fn delete_snapshot(&self, snapshot: &Identity, owner: Uuid, request: Uuid) -> Result<Submitted, ProviderError> {
        let url = self.url("snapshots", &snapshot.id)?;
        let (_, etag) = self.inspect_owned(&url, snapshot, Some(owner)).await?;
        delete_resource(&self.client, &snapshot.id, &url, etag.as_deref(), request).await
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }

    async fn describe(&self, held: Resource<ManagedDisk>) -> Result<Found<Disk>, ProviderError> {
        require_region(held.location.as_deref(), &self.location.region)?;
        self.location
            .zone
            .as_ref()
            .is_none_or(|zone| held.zones.contains(zone))
            .ok_or_else(|| ProviderError::sdk(Provider::Azure, "locate the managed disk")(format!("found zones [{}], expected zone {:?}", held.zones.iter().join(", "), self.location.zone)))?;
        let owner = tagged_owner(&held);
        let id = held.id.as_deref().ok_or_else(|| omitted("disk ARM ID"))?;
        let properties = held.properties.as_ref().ok_or_else(|| omitted("disk properties"))?;
        let immutable = properties.unique_id.as_deref().ok_or_else(|| omitted("disk unique ID"))?;
        let bytes =
            properties.disk_size_bytes.or_else(|| properties.disk_size_gb.and_then(|gib| u64::try_from(gib).ok()).map(|gib| ByteSize::gib(gib).as_u64())).ok_or_else(|| omitted("disk capacity"))?;
        let machines = held.managed_by.iter().chain(&held.managed_by_extended).unique_by(|machine| machine.to_ascii_lowercase());
        let attached = join_all(machines.map(async |machine| {
            let current: Resource<VirtualMachine> = self.client.get(machine_url(&self.location, machine)?).await?;
            let interface = current
                .properties
                .and_then(|current| current.storage_profile)
                .and_then(|storage| storage.data_disks.into_iter().find(|disk| same_id(disk.id(), Some(id))))
                .map(|disk| disk.lun.to_string());
            Ok::<_, ProviderError>(Attachment { machine: machine.clone(), interface })
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        Ok(Found::new(id, immutable, owner, properties.is_ready(), Disk { bytes: Some(bytes), attached }))
    }

    async fn data_disks(&self, disk: &Identity, machine: MachineIdentity<'_>, owner: Option<Uuid>) -> Result<Vec<DataDisk>, ProviderError> {
        let url = self.url("disks", &disk.id)?;
        let (found, held) = futures::join!(owned(&self.client, &self.location, machine), self.inspect_owned(&url, disk, owner));
        let found = found?;
        held?;
        found
            .properties
            .and_then(|properties| properties.storage_profile)
            .map(|storage| storage.data_disks)
            .ok_or_else(|| ProviderError::sdk(Provider::Azure, "observe the virtual machine's data disks")(format!("{} lacks a storage profile", machine.id)))
    }

    async fn change_attachments(&self, disk: &Identity, machine: MachineIdentity<'_>, change: &Value, request: Uuid) -> Result<Submitted, ProviderError> {
        let url = machine_url(&self.location, machine.id)?;
        let mut command = url.clone();
        command.path_segments_mut().map_err(|()| ProviderError::sdk(Provider::Azure, "address the Azure disk attachment")(url.to_string()))?.push("attachDetachDataDisks");
        let response = self.client.mutate("change Azure disk attachments", Method::Post, &command, None, Some(request), Some(change)).await?;
        submitted(&disk.id, &command, &url, &response, false)
    }

    async fn inspect(&self, url: &Url, disk: &Identity) -> Result<(Resource<ManagedDisk>, Option<String>), ProviderError> {
        let response = self.client.send(Request::new(url.clone(), Method::Get)).await.map_err(ProviderError::sdk(Provider::Azure, "observe the managed disk or snapshot"))?;
        let found = parse(response.body().as_ref()).map_err(ProviderError::sdk(Provider::Azure, "decode the managed disk or snapshot"))?;
        require_identity(&found, disk)?;
        let etag = found.etag.clone().or_else(|| response.headers().get_optional_str(&ETAG).map(str::to_owned));
        Ok((found, etag))
    }

    async fn inspect_owned(&self, url: &Url, disk: &Identity, owner: Option<Uuid>) -> Result<(Resource<ManagedDisk>, Option<String>), ProviderError> {
        let inspected = self.inspect(url, disk).await?;
        let expected = owner.map(|owner| owner.to_string());
        let actual = inspected.0.tag(OWNER_TAG);
        (actual == expected.as_deref()).ok_or_else(|| ProviderError::sdk(Provider::Azure, "observe managed disk ownership")(format!("{} has owner {actual:?}, expected {expected:?}", disk.id)))?;
        Ok(inspected)
    }

    async fn patch(&self, url: &Url, disk: &Identity, etag: Option<&str>, update: &Value, request: Uuid) -> Result<Submitted, ProviderError> {
        let response = self.client.mutate("update the managed disk", Method::Patch, url, etag.map(Revision::Match), Some(request), Some(update)).await?;
        submitted(&disk.id, url, url, &response, true)
    }

    async fn recover(&self, kind: &str, owner: Uuid, is_related: impl FnOnce(&ManagedDisk) -> bool) -> Result<Option<Resource<ManagedDisk>>, ProviderError> {
        let url = self.owned_url(kind, owner)?;
        let found: Option<Resource<ManagedDisk>> = self.client.find(&url).await?;
        found
            .map(|found| {
                (owns(&url, owner, &found) && found.properties.as_ref().is_some_and(is_related))
                    .then_some(found)
                    .ok_or_else(|| ProviderError::sdk(Provider::Azure, "recover the managed disk or snapshot")(format!("{} has a different owner or source", url.path())))
            })
            .transpose()
    }

    fn url(&self, kind: &str, id: &str) -> Result<Url, ProviderError> { identified_url(&self.location.subscription, id, "Microsoft.Compute", kind, DISK_API) }

    fn owned_url(&self, kind: &str, owner: Uuid) -> Result<Url, ProviderError> {
        let name = format!("resource-{}", owner.simple());
        resource_url(&self.location.subscription, &["resourceGroups", &self.resource_group, "providers", "Microsoft.Compute", kind, &name], DISK_API)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManagedDisk {
    pub unique_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    #[serde(rename = "diskSizeGB")]
    disk_size_gb: Option<i32>,
    disk_size_bytes: Option<u64>,
    creation_data: Option<CreationData>,
}

impl ManagedDisk {
    fn is_ready(&self) -> bool { self.provisioning_state == Some(PollerStatus::Succeeded) }

    fn copies(&self, disk: &str) -> bool {
        self.creation_data.as_ref().is_some_and(|source| same_id(source.create_option.as_deref(), Some("Copy")) && same_id(source.source_resource_id.as_deref(), Some(disk)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreationData {
    create_option: Option<String>,
    source_resource_id: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn get(client: &Client, subscription: &str, id: &str) -> Result<Resource<ManagedDisk>, ProviderError> {
    client.get(identified_url(subscription, id, "Microsoft.Compute", "disks", DISK_API)?).await
}

fn require_identity(found: &Resource<ManagedDisk>, expected: &Identity) -> Result<(), ProviderError> {
    (same_id(found.id.as_deref(), Some(&expected.id)) && same_id(found.properties.as_ref().and_then(|properties| properties.unique_id.as_deref()), Some(&expected.immutable)))
        .ok_or_else(|| ProviderError::sdk(Provider::Azure, "identify the managed disk or snapshot")(format!("{} no longer identifies {}", expected.id, expected.immutable)))
}

fn source(kind: &str, resource: Option<&Identity>) -> Value {
    match resource {
        Some(resource) => json!({ "createOption": kind, "sourceResourceId": resource.id }),
        None => json!({ "createOption": kind }),
    }
}

fn size(bytes: NonZero<u64>) -> Result<i32, ProviderError> {
    i32::try_from(gibibytes(Provider::Azure, bytes)?.get()).map_err(ProviderError::sdk(Provider::Azure, "represent the managed disk size in GiB"))
}

fn logical_unit(unit: u32) -> Result<i32, ProviderError> { i32::try_from(unit).map_err(ProviderError::sdk(Provider::Azure, "represent the logical unit number")) }
