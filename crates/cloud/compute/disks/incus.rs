use core::num::NonZero;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use reqwest::header::{HeaderValue, IF_MATCH};
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::{Client, OperationId};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Attachment, Disk, Slot};
use crate::machines::MachineIdentity;
use crate::machines::incus::devices::{self, Device};
use crate::machines::incus::{InstanceChange, OWNER_KEY, change_instance, existing};
use crate::resource::{Found, Identity, Lookup, Operation, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Disks {
    client: Client,
    pool: Option<String>,
}

impl Disks {
    #[must_use]
    pub const fn new(client: Client, pool: Option<String>) -> Self { Self { client, pool } }

    pub(crate) async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Found<Disk>>, ProviderError> {
        let pool = self.pool()?;
        let name = match lookup {
            Lookup::Id(name) => name.to_owned(),
            Lookup::Owner(owner) => volume_name(owner),
        };
        let Some(held) = self.volume(pool, &name).await? else { return Ok(None) };
        if let Lookup::Owner(owner) = lookup {
            owns_volume(&held, &name, owner)?;
        }
        let attached = self.attachments(pool, &held).await?;
        let bytes = held.config.get("size").and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64());
        Ok(Some(Found::new(&name, &format!("{pool}/{name}"), held.owner(), true, Disk { bytes, attached })))
    }

    pub(crate) async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submitted, ProviderError> {
        #[derive(Serialize)]
        struct CopyFrom<'pool> {
            #[serde(rename = "type")]
            kind: &'static str,
            pool: &'pool str,
            name: String,
        }

        #[derive(Serialize)]
        struct Create<'input> {
            name: &'input str,
            content_type: &'static str,
            #[serde(rename = "type")]
            kind: &'static str,
            config: BTreeMap<&'static str, String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            source: Option<CopyFrom<'input>>,
        }

        let error = ProviderError::sdk(PROVIDER, "restore the volume snapshot");
        let (pool, name) = (self.pool()?, volume_name(owner));
        let source = match snapshot {
            None => None,
            Some(snapshot) => {
                let (source_pool, locator) =
                    snapshot.immutable.split_once('/').filter(|(_, locator)| *locator == snapshot.id).ok_or_else(|| error("the snapshot differs from its recorded identity"))?;
                let (volume, label) = snapshot_parts(locator)?;
                let found = self.volume_snapshot(source_pool, volume, label).await?.ok_or_else(|| error("the source snapshot does not exist"))?;
                (found.content_type == "block").ok_or_else(|| error("the source snapshot is not of a block volume"))?;
                Some((source_pool, snapshot.id.clone()))
            }
        };
        let body = Create {
            name: &name,
            content_type: "block",
            kind: "custom",
            config: core::iter::once((OWNER_KEY, owner.to_string())).chain([("size", format!("{bytes}B"))]).collect(),
            source: source.map(|(source_pool, locator)| CopyFrom { kind: "copy", pool: source_pool, name: locator }),
        };
        let operation = self.client.submit(self.client.request(Method::POST, &["storage-pools", pool, "volumes", "custom"])?.json(&body)).await?;
        Ok(Submitted::new(name, operation.map(Operation::Incus)))
    }

    pub(crate) async fn adopt(&self, disk: &Identity, owner: Uuid) -> Result<Submitted, ProviderError> {
        let (pool, name) = (self.pool_of(disk)?, disk.id.as_str());
        let route = ["storage-pools", pool, "volumes", "custom", name];
        let (held, etag) = self
            .client
            .find_named(&route, name, |volume: &StorageVolume| &volume.name)
            .await?
            .ok_or_else(|| ProviderError::sdk(PROVIDER, "adopt a volume")(format!("volume {pool}/{name} does not exist")))?;
        match held.config.get(OWNER_KEY) {
            Some(_) => owns_volume(&held, name, owner).map(|()| Submitted::new(name, None)),
            None => {
                let mut config = held.config;
                config.insert(OWNER_KEY.to_owned(), owner.to_string());
                self.update_volume(name, &route, etag, VolumeUpdate { config, description: held.description }).await
            }
        }
    }

    pub(crate) async fn grow(&self, disk: &Identity, size: NonZero<u64>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (pool, name) = (self.pool_of(disk)?, disk.id.as_str());
        let owner = recorded(disk, owner)?;
        let segments = ["storage-pools", pool, "volumes", "custom", name];
        let (held, etag) = self
            .client
            .find_named(&segments, name, |volume: &StorageVolume| &volume.name)
            .await?
            .ok_or_else(|| ProviderError::sdk(PROVIDER, "resize a volume")(format!("volume {pool}/{name} does not exist")))?;
        owns_volume(&held, name, owner)?;
        let observed = held
            .config
            .get("size")
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .parse::<ByteSize>()
                    .map(|capacity| capacity.as_u64())
                    .map_err(|reason| ProviderError::sdk(PROVIDER, "resize a volume")(format!("could not parse size `{value}` for {pool}/{name}: {reason}")))
            })
            .transpose()?;
        match observed {
            Some(old) if old == size.get() => Ok(Submitted::new(name, None)),
            Some(old) if old > size.get() => Err(ProviderError::sdk(PROVIDER, "resize a volume")(format!("refusing to shrink {pool}/{name} from {old} to {size} bytes"))),
            _ => {
                let mut config = held.config;
                config.insert("size".to_owned(), format!("{size}B"));
                self.update_volume(name, &segments, etag, VolumeUpdate { config, description: held.description }).await
            }
        }
    }

    pub(crate) async fn attach(&self, disk: &Identity, machine: MachineIdentity<'_>, slot: Option<&Slot>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let name = match slot {
            Some(Slot::Device(name)) => name,
            Some(Slot::Lun(_)) => return Err(ProviderError::configuration(PROVIDER, &disk.id, "Incus uses a device name")),
            None => &disk.id,
        };
        let pool = self.pool_of(disk)?;
        self.change(disk, machine, owner, InstanceChange::Attach { name, device: Device::Volume { pool, name: &disk.id } }).await
    }

    pub(crate) async fn detach(&self, disk: &Identity, machine: MachineIdentity<'_>, interface: Option<&str>, owner: Option<Uuid>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let pool = self.pool_of(disk)?;
        self.change(disk, machine, owner, InstanceChange::DetachVolume { label: interface.unwrap_or(&disk.id), pool, volume: &disk.id }).await
    }

    pub(crate) async fn delete(&self, disk: &Identity, owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (pool, name) = (self.pool_of(disk)?, disk.id.as_str());
        let route = ["storage-pools", pool, "volumes", "custom", name];
        match self.client.find_named(&route, name, |volume: &StorageVolume| &volume.name).await? {
            Some((held, etag)) => {
                owns_volume(&held, name, owner)?;
                self.client.submit(if_match(self.client.request(Method::DELETE, &route)?, etag)).await.map(|operation| Submitted::new(name, operation.map(Operation::Incus)))
            }
            None => Ok(Submitted::new(name, None)),
        }
    }

    pub(crate) async fn read_snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Found<()>>, ProviderError> {
        let pool = self.pool()?;
        let locator = match (lookup, disk) {
            (Lookup::Id(locator), _) => locator.to_owned(),
            (Lookup::Owner(owner), Some(disk)) => {
                self.pool_of(disk)?;
                format!("{}/{}", disk.id, volume_name(owner))
            }
            (Lookup::Owner(_), None) => return Ok(None),
        };
        let (volume, label) = snapshot_parts(&locator)?;
        Ok(self.volume_snapshot(pool, volume, label).await?.map(|snapshot| Found::new(&locator, &format!("{pool}/{locator}"), snapshot.owner(), true, ())))
    }

    pub(crate) async fn create_snapshot(&self, disk: &Identity, disk_owner: Option<Uuid>, owner: Uuid) -> Result<Submitted, ProviderError> {
        #[derive(Serialize)]
        struct Create<'snapshot> {
            name: &'snapshot str,
        }

        let (pool, volume, name) = (self.pool_of(disk)?, disk.id.as_str(), &volume_name(owner));
        self.require_owned(pool, volume, recorded(disk, disk_owner)?).await?;
        let operation = self.client.start(self.client.request(Method::POST, &["storage-pools", pool, "volumes", "custom", volume, "snapshots"])?.json(&Create { name })).await?;
        Ok(Submitted::new(format!("{volume}/{name}"), Some(Operation::Incus(operation))))
    }

    pub(crate) async fn delete_snapshot(&self, snapshot: &Identity, owner: Uuid, _request: Uuid) -> Result<Submitted, ProviderError> {
        let pool = self.pool_of(snapshot)?;
        let (volume, name) = snapshot_parts(&snapshot.id)?;
        let path = ["storage-pools", pool, "volumes", "custom", volume, "snapshots", name];
        match self.client.find_named(&path, name, |found: &VolumeSnapshot| &found.name).await? {
            None => Ok(Submitted::new(&snapshot.id, None)),
            Some((held, revision)) if held.owner() == Some(owner) =>
                self.client.submit(if_match(self.client.request(Method::DELETE, &path)?, revision)).await.map(|operation| Submitted::new(&snapshot.id, operation.map(Operation::Incus))),
            Some(_) => Err(ProviderError::sdk(PROVIDER, "match the snapshot owner")(format!("snapshot {pool}/{volume}/{name} does not belong to {owner}"))),
        }
    }

    pub(crate) async fn status(&self, operation: &OperationId) -> Result<Progress, ProviderError> { self.client.operation(*operation).await }

    async fn change(&self, disk: &Identity, machine: MachineIdentity<'_>, owner: Option<Uuid>, change: InstanceChange<'_>) -> Result<Submitted, ProviderError> {
        let pool = self.pool_of(disk)?;
        let (instance, volume) = futures::join!(existing(&self.client, machine.id), self.require_owned(pool, &disk.id, recorded(disk, owner)?));
        volume?;
        (instance?.0.uuid() == Some(machine.immutable)).ok_or_else(|| ProviderError::configuration(PROVIDER, machine.id, "the instance's UUID changed"))?;
        change_instance(&self.client, machine.id, machine.owner(PROVIDER)?, change).await.map(|operation| Submitted::new(&disk.id, operation.map(Operation::Incus)))
    }

    async fn require_owned(&self, pool: &str, name: &str, owner: Uuid) -> Result<(), ProviderError> {
        let held = self.volume(pool, name).await?.ok_or_else(|| ProviderError::configuration(PROVIDER, name, "the volume does not exist"))?;
        owns_volume(&held, name, owner)
    }

    async fn volume(&self, pool: &str, name: &str) -> Result<Option<StorageVolume>, ProviderError> {
        self.client.find_named(&["storage-pools", pool, "volumes", "custom", name], name, |volume: &StorageVolume| &volume.name).await.map(|held| held.map(|(volume, _)| volume))
    }

    async fn attachments(&self, pool: &str, volume: &StorageVolume) -> Result<Vec<Attachment>, ProviderError> {
        let devices = join_all(volume.used_by.iter().map(async |reference| {
            let endpoint = Url::parse("http://localhost").and_then(|root| root.join(reference)).map_err(ProviderError::sdk(PROVIDER, "decode the volume consumer URL"))?;
            let Some(mut path) = endpoint.path_segments() else { return Ok::<_, ProviderError>(Vec::new()) };
            match (path.next(), path.next(), path.next(), path.next()) {
                (Some("1.0"), Some("instances"), Some(name), None) => {
                    let project = endpoint.query_pairs().find(|(key, _)| key == "project").map_or_else(|| String::from("default"), |(_, value)| value.into_owned());
                    (project == self.client.project()).ok_or_else(|| ProviderError::configuration(PROVIDER, name, "the volume is shared with another Incus project"))?;
                    let (instance, _) = existing(&self.client, name).await?;
                    Ok(instance
                        .expanded_devices
                        .into_iter()
                        .filter(|(_, device)| devices::is_volume(device, pool, &volume.name))
                        .map(|(slot, _)| Attachment { machine: name.to_owned(), interface: Some(slot) })
                        .collect())
                }
                _ => Ok(Vec::new()),
            }
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        Ok(devices.into_iter().flatten().collect())
    }

    async fn volume_snapshot(&self, pool: &str, volume: &str, name: &str) -> Result<Option<VolumeSnapshot>, ProviderError> {
        self.client
            .find_named(&["storage-pools", pool, "volumes", "custom", volume, "snapshots", name], name, |snapshot: &VolumeSnapshot| &snapshot.name)
            .await
            .map(|held| held.map(|(snapshot, _)| snapshot))
    }

    async fn update_volume(&self, name: &str, route: &[&str], etag: Option<HeaderValue>, update: VolumeUpdate) -> Result<Submitted, ProviderError> {
        let etag = etag.ok_or_else(|| ProviderError::sdk(PROVIDER, "update a volume")("the provider omitted the volume ETag"))?;
        let request = self.client.request(Method::PUT, route)?.header(IF_MATCH, etag).json(&update);
        self.client.submit(request).await.map(|operation| Submitted::new(name, operation.map(Operation::Incus)))
    }

    fn pool(&self) -> Result<&str, ProviderError> { self.pool.as_deref().ok_or_else(|| ProviderError::configuration(PROVIDER, "a custom volume", "select a storage pool")) }

    fn pool_of(&self, identity: &Identity) -> Result<&str, ProviderError> {
        self.pool().and_then(|pool| {
            (identity.immutable == format!("{pool}/{}", identity.id)).then_some(pool).ok_or_else(|| ProviderError::configuration(PROVIDER, &identity.id, "the resource is in another storage pool"))
        })
    }
}

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
struct StorageVolume {
    name: String,
    description: String,
    config: BTreeMap<String, String>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    used_by: Vec<String>,
}

impl StorageVolume {
    fn owner(&self) -> Option<Uuid> { self.config.get(OWNER_KEY).and_then(|value| value.parse().ok()) }
}

#[derive(Debug, Clone, Deserialize)]
struct VolumeSnapshot {
    name: String,
    content_type: String,
}

impl VolumeSnapshot {
    fn owner(&self) -> Option<Uuid> { self.name.strip_prefix("volume-").and_then(|attempt| attempt.parse().ok()) }
}

#[derive(Serialize)]
struct VolumeUpdate {
    config: BTreeMap<String, String>,
    description: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn if_match(request: reqwest::RequestBuilder, etag: Option<HeaderValue>) -> reqwest::RequestBuilder {
    match etag {
        Some(etag) => request.header(IF_MATCH, etag),
        None => request,
    }
}

fn owns_volume(volume: &StorageVolume, name: &str, owner: Uuid) -> Result<(), ProviderError> {
    (name == volume.name && volume.owner() == Some(owner)).ok_or_else(|| ProviderError::sdk(PROVIDER, "match the volume owner")(format!("volume {name} does not belong to {owner}")))
}

fn recorded(disk: &Identity, owner: Option<Uuid>) -> Result<Uuid, ProviderError> {
    owner.ok_or_else(|| ProviderError::configuration(PROVIDER, &disk.id, "changing a volume requires its recorded owner"))
}

fn snapshot_parts(locator: &str) -> Result<(&str, &str), ProviderError> {
    locator
        .split('/')
        .collect_tuple()
        .filter(|(volume, label)| !volume.is_empty() && !label.is_empty())
        .ok_or_else(|| ProviderError::configuration(PROVIDER, locator, "a volume snapshot is named by its volume and snapshot"))
}

fn volume_name(owner: Uuid) -> String { format!("volume-{}", owner.simple()) }
