use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::VersionedResource;
use zirbana_accounts::{Operation, ProviderError};

use super::{Attachment, Disk, DiskProvider};
use crate::machines::incus::{OWNER_KEY, PROVIDER, Project, is_volume, name_of, owner, refused, volume};
use crate::machines::{Instance, MachineIdentity};
use crate::resource::{Identity, Lookup, Observation, Submission, recorded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VolumeContent {
    Block,
    Filesystem,
    Iso,
}

#[derive(Debug, Clone, Copy)]
pub struct VolumeMount<'mount> {
    pub device: &'mount str,
    pub path: &'mount str,
    pub read_only: bool,
}

#[serde_as]
#[derive(Deserialize)]
struct StorageVolume {
    name: String,
    content_type: VolumeContent,
    created_at: Timestamp,
    description: String,
    #[serde_as(as = "DefaultOnNull")]
    config: BTreeMap<String, String>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    used_by: Vec<String>,
}

impl StorageVolume {
    fn describe(&self, pool: &str, attached: Vec<Attachment>) -> Result<Observation<Disk>, ProviderError> {
        let bytes = self
            .config
            .get("size")
            .filter(|size| !size.is_empty())
            .map(|size| size.parse::<ByteSize>().map(|size| size.as_u64()))
            .transpose()
            .map_err(ProviderError::sdk(PROVIDER, "decode the Incus volume size"))?;
        Ok(Observation::new(&self.name, format!("{pool}/{}@{}", self.name, self.created_at), owner(&self.config)?, true, Disk { bytes, attached }))
    }
}

#[derive(Deserialize)]
struct VolumeSnapshot {
    name: String,
    content_type: VolumeContent,
    created_at: Timestamp,
}

impl VolumeSnapshot {
    fn describe(&self, pool: &str, volume: &str) -> Observation<()> {
        let owner = self.name.strip_prefix("volume-").and_then(|owner| owner.parse().ok());
        let id = format!("{volume}/{}", self.name);
        Observation::new(&id, format!("{pool}/{id}@{}", self.created_at), owner, true, ())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl DiskProvider for Project {
    fn size_step(&self) -> NonZero<u64> { NonZero::<u64>::MIN }

    async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> {
        self.create_volume(&name_of("volume", Lookup::Owner(owner)), VolumeContent::Block, Some(bytes), snapshot, owner).await
    }

    async fn adopt(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.configure(disk, |volume| Ok(volume.config.insert(OWNER_KEY.to_owned(), owner.to_string()).is_none())).await
    }

    async fn grow(&self, disk: &Observation<Disk>, bytes: NonZero<u64>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.configure(disk, |volume| match volume.describe(self.pool()?, Vec::new())?.observed.bytes {
            Some(held) if held == bytes.get() => Ok(false),
            Some(held) if held < bytes.get() => {
                volume.config.insert("size".to_owned(), format!("{bytes}B"));
                Ok(true)
            }
            _ => Err(refused(&disk.identity.id, "growing it requires a known smaller size")),
        })
        .await
    }

    async fn attach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, interface: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (pool, id) = (self.pool()?, &disk.identity.id);
        let held = self.identified_volume(disk).await?;
        (held.value.content_type == VolumeContent::Block).ok_or_else(|| refused(id, "a filesystem volume needs an explicit mount path"))?;
        self.attach_device(machine.into(), interface.unwrap_or(id), volume(pool, id)).await
    }

    async fn detach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, held: &Attachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (pool, id) = (self.pool()?, &disk.identity.id);
        let label = held.interface.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        self.edit(machine.into(), |instance| match instance.expanded_devices.get(label).map(|current| is_volume(current, pool, id)) {
            None => Ok(false),
            Some(true) if instance.devices().remove(label).is_some() => Ok(true),
            Some(_) => Err(refused(label, "the device is inherited or no longer refers to this volume")),
        })
        .await
    }

    async fn delete(&self, disk: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (pool, name) = (self.pool()?, disk.identity.id.as_str());
        let path = ["storage-pools", pool, "volumes", "custom", name];
        let snapshots = self.client.read::<Vec<String>>(&["storage-pools", pool, "volumes", "custom", name, "snapshots"], &[]).await?;
        snapshots.is_empty().ok_or_else(|| refused(name, "the volume still has snapshots"))?;
        let Some(VersionedResource { value, etag }) = self.volume_in(pool, name).await? else { return Ok(None) };
        value.used_by.is_empty().ok_or_else(|| refused(name, "the volume is still in use"))?;
        let found = value.describe(pool, Vec::new())?;
        recorded(PROVIDER, Some(found), (name, &disk.identity.immutable), disk.owner)?;
        self.client.submit(Method::DELETE, &path, etag, None::<&Value>).await
    }

    async fn snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> {
        let locator = match (lookup, disk) {
            (Lookup::Id(locator), _) => locator.to_owned(),
            (Lookup::Owner(_), Some(disk)) => format!("{}/{}", disk.id, name_of("volume", lookup)),
            (Lookup::Owner(_), None) => return Ok(None),
        };
        let (volume, name) = parts(&locator)?;
        let pool = self.pool()?;
        let Some(found) = self.volume_snapshot(pool, volume, name).await? else { return Ok(None) };
        let observation = found.value.describe(pool, volume);
        (!matches!(lookup, Lookup::Owner(expected) if observation.owner != Some(expected))).ok_or_else(|| refused(&locator, "the snapshot with the derived name has another owner"))?;
        Ok(Some(observation))
    }

    async fn create_snapshot(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (volume, name) = (&disk.identity.id, name_of("volume", Lookup::Owner(owner)));
        let operation = self.client.submit(Method::POST, &["storage-pools", self.pool()?, "volumes", "custom", volume, "snapshots"], None, Some(&json!({ "name": name }))).await?;
        Ok(Submission::new(format!("{volume}/{name}"), operation))
    }

    async fn delete_snapshot(&self, snapshot: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (volume, name) = parts(&snapshot.identity.id)?;
        let pool = self.pool()?;
        let Some(VersionedResource { value, etag }) = self.volume_snapshot(pool, volume, name).await? else { return Ok(None) };
        recorded(PROVIDER, Some(value.describe(pool, volume)), (&snapshot.identity.id, &snapshot.identity.immutable), snapshot.owner)?;
        self.client.submit(Method::DELETE, &["storage-pools", pool, "volumes", "custom", volume, "snapshots", name], etag, None::<&Value>).await
    }
}

impl Project {
    pub async fn create_volume(&self, name: &str, content: VolumeContent, bytes: Option<NonZero<u64>>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> {
        (content != VolumeContent::Iso).ok_or_else(|| refused(name, "creating an ISO volume needs an uploaded image"))?;
        let source = match snapshot {
            None => json!({}),
            Some(source) => {
                let (pool, _) = source.immutable.split_once('/').ok_or_else(|| refused(&source.id, "the snapshot has no storage pool"))?;
                let (volume, label) = parts(&source.id)?;
                let found = self.volume_snapshot(pool, volume, label).await?;
                found
                    .is_some_and(|found| found.value.content_type == content && found.value.describe(pool, volume).identity == *source)
                    .ok_or_else(|| refused(&source.id, "the source differs from its recorded volume snapshot or content type"))?;
                json!({ "type": "copy", "pool": pool, "name": source.id })
            }
        };
        let config: BTreeMap<_, _> = core::iter::once((OWNER_KEY, owner.to_string())).chain(bytes.map(|bytes| ("size", format!("{bytes}B")))).collect();
        let body = json!({ "name": name, "type": "custom", "content_type": content, "source": source, "config": config });
        let operation = self.client.submit(Method::POST, &["storage-pools", self.pool()?, "volumes", "custom"], None, Some(&body)).await?;
        Ok(Submission::new(name, operation))
    }

    pub async fn mount_volume(&self, disk: &Observation<Disk>, machine: MachineIdentity<'_>, mount: VolumeMount<'_>) -> Result<Submission, ProviderError> {
        let id = &disk.identity.id;
        let held = self.identified_volume(disk).await?;
        (held.value.content_type == VolumeContent::Filesystem && mount.path.starts_with('/') && mount.path != "/")
            .ok_or_else(|| refused(id, "mounting requires a filesystem volume and an absolute guest path below the root"))?;
        let mut device = volume(self.pool()?, id);
        device.extend([("path".to_owned(), mount.path.to_owned()), ("readonly".to_owned(), mount.read_only.to_string())]);
        let operation = self.attach_device(machine, mount.device, device).await?;
        Ok(Submission::new(id, operation))
    }

    async fn attach_device(&self, machine: MachineIdentity<'_>, label: &str, configuration: BTreeMap<String, String>) -> Result<Option<Operation>, ProviderError> {
        self.edit(machine, |instance| match instance.expanded_devices.get(label) {
            Some(held) if *held == configuration => Ok(false),
            Some(_) => Err(refused(label, "the instance already has a device with this name")),
            None => {
                instance.devices().insert(label.to_owned(), configuration);
                Ok(true)
            }
        })
        .await
    }

    async fn identified_volume(&self, disk: &Observation<Disk>) -> Result<VersionedResource<StorageVolume>, ProviderError> {
        let (pool, name) = (self.pool()?, disk.identity.id.as_str());
        let held = self.volume_in(pool, name).await?.ok_or_else(|| refused(name, "it does not exist"))?;
        recorded(PROVIDER, Some(held.value.describe(pool, Vec::new())?), (name, &disk.identity.immutable), disk.owner)?;
        Ok(held)
    }

    pub(crate) async fn read_disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        let locator = name_of("volume", lookup);
        let (pool, name) = match locator.split_once('/') {
            Some((pool, name)) => (pool, name),
            None => (self.pool()?, locator.as_str()),
        };
        let Some(VersionedResource { value: held, .. }) = self.volume_in(pool, name).await? else { return Ok(None) };
        let attached = join_all(held.used_by.iter().map(async |user| self.attachments(user, pool, name).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let observed = held.describe(pool, attached.into_iter().flatten().collect())?;
        (!matches!(lookup, Lookup::Owner(expected) if observed.owner != Some(expected))).ok_or_else(|| refused(name, "the volume with the derived name has another owner"))?;
        Ok(Some(observed))
    }

    async fn attachments(&self, user: &str, pool: &str, name: &str) -> Result<Vec<Attachment>, ProviderError> {
        let user = Url::parse("http://localhost").and_then(|root| root.join(user)).map_err(ProviderError::sdk(PROVIDER, "decode the volume's user"))?;
        let project = user.query_pairs().find(|(key, _)| key == "project").map_or_else(|| "default".to_owned(), |(_, project)| project.into_owned());
        let machine = user.path().strip_prefix("/1.0/instances/").filter(|machine| !machine.contains('/') && project == self.client.project());
        let Some(machine) = machine else { return Ok(vec![Attachment { machine: user.to_string(), interface: None }]) };
        let devices = self.native(Lookup::Id(machine)).await?.map_or_default(|held| held.value.expanded_devices);
        let interfaces =
            devices.into_iter().filter(|(_, device)| is_volume(device, pool, name)).map(|(label, _)| Attachment { machine: machine.to_owned(), interface: Some(label) }).collect::<Vec<_>>();
        Ok(if interfaces.is_empty() { vec![Attachment { machine: machine.to_owned(), interface: None }] } else { interfaces })
    }

    async fn configure(&self, disk: &Observation<Disk>, change: impl FnOnce(&mut StorageVolume) -> Result<bool, ProviderError>) -> Result<Option<Operation>, ProviderError> {
        let (pool, name) = (self.pool()?, disk.identity.id.as_str());
        let VersionedResource { value: mut held, etag } = self.identified_volume(disk).await?;
        if change(&mut held)? {
            let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, name))?;
            let body = json!({ "description": held.description, "config": held.config });
            self.client.submit(Method::PUT, &["storage-pools", pool, "volumes", "custom", name], Some(etag), Some(&body)).await
        } else {
            Ok(None)
        }
    }

    async fn volume_in(&self, pool: &str, name: &str) -> Result<Option<VersionedResource<StorageVolume>>, ProviderError> {
        let found = self.client.find::<StorageVolume>(&["storage-pools", pool, "volumes", "custom", name]).await?;
        found.as_ref().is_none_or(|found| found.value.name == name).then_some(found).ok_or_else(|| refused(name, "Incus returned another volume"))
    }

    async fn volume_snapshot(&self, pool: &str, volume: &str, name: &str) -> Result<Option<VersionedResource<VolumeSnapshot>>, ProviderError> {
        let found = self.client.find::<VolumeSnapshot>(&["storage-pools", pool, "volumes", "custom", volume, "snapshots", name]).await?;
        found.as_ref().is_none_or(|found| found.value.name == name).then_some(found).ok_or_else(|| refused(name, "Incus returned another volume snapshot"))
    }

    fn pool(&self) -> Result<&str, ProviderError> { self.pool.as_deref().ok_or_else(|| refused("a storage volume", "select a storage pool")) }
}

fn parts(locator: &str) -> Result<(&str, &str), ProviderError> {
    locator.split_once('/').filter(|(volume, name)| !volume.is_empty() && !name.is_empty() && !name.contains('/')).ok_or_else(|| refused(locator, "a snapshot is named by its volume and its own name"))
}
