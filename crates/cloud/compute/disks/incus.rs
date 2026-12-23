use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::VersionedResource;
use zirbana_accounts::{Operation, ProviderError};

use super::{Attachment, Disk, DiskProvider};
use crate::machines::Instance;
use crate::machines::incus::{OWNER_KEY, PROVIDER, Project, is_volume, name_of, refused, volume};
use crate::resource::{Identity, Lookup, Observation, Submission};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize, Serialize)]
struct StorageVolume {
    description: String,
    config: BTreeMap<String, String>,
    #[serde(default, skip_serializing)]
    #[serde_as(as = "DefaultOnNull")]
    used_by: Vec<String>,
}

#[derive(Deserialize)]
struct VolumeSnapshot {
    name: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl DiskProvider for Project {
    fn size_step(&self) -> NonZero<u64> { NonZero::<u64>::MIN }

    async fn create(&self, bytes: NonZero<u64>, snapshot: Option<&Identity>, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = name_of("volume", Lookup::Owner(owner));
        let mut body = json!({ "name": name, "type": "custom", "content_type": "block", "config": { (OWNER_KEY): owner, "size": format!("{bytes}B") } });
        if let (Some(source), Some(fields)) = (snapshot, body.as_object_mut()) {
            let pool = source.immutable.strip_suffix(&format!("/{}", source.id)).ok_or_else(|| refused(&source.id, "the snapshot no longer has its recorded identity"))?;
            fields.insert("source".to_owned(), json!({ "type": "copy", "pool": pool, "name": source.id }));
        }
        let operation = self.client.submit(Method::POST, &["storage-pools", self.pool()?, "volumes", "custom"], None, Some(&body)).await?;
        Ok(Submission::new(name, operation))
    }

    async fn adopt(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.configure(&disk.identity.id, (OWNER_KEY, owner.to_string())).await }

    async fn grow(&self, disk: &Observation<Disk>, bytes: NonZero<u64>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.configure(&disk.identity.id, ("size", format!("{bytes}B"))).await }

    async fn attach(&self, disk: &Observation<Disk>, machine: &Observation<Instance>, interface: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (pool, id) = (self.pool()?, &disk.identity.id);
        self.edit(&machine.identity.id, |settings| drop(settings.devices.insert(interface.unwrap_or(id).to_owned(), volume(pool, id)))).await
    }

    async fn detach(&self, _: &Observation<Disk>, held: &Attachment, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.edit(&held.machine, |settings| settings.devices.retain(|label, _| Some(label) != held.interface.as_ref())).await
    }

    async fn delete(&self, disk: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.remove(&["storage-pools", self.pool()?, "volumes", "custom", &disk.identity.id]).await
    }

    async fn snapshot(&self, disk: Option<&Identity>, lookup: Lookup<'_>) -> Result<Option<Observation<()>>, ProviderError> {
        let locator = match (lookup, disk) {
            (Lookup::Id(locator), _) => locator.to_owned(),
            (Lookup::Owner(_), Some(disk)) => format!("{}/{}", disk.id, name_of("volume", lookup)),
            (Lookup::Owner(_), None) => return Ok(None),
        };
        let (volume, name) = parts(&locator)?;
        let pool = self.pool()?;
        let found = self.client.find::<VolumeSnapshot>(&["storage-pools", pool, "volumes", "custom", volume, "snapshots", name]).await?;
        Ok(found.map(|found| {
            let owner = found.value.name.rsplit('/').next().and_then(|label| label.strip_prefix("volume-")?.parse().ok());
            Observation::new(&locator, format!("{pool}/{locator}"), owner, true, ())
        }))
    }

    async fn create_snapshot(&self, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (volume, name) = (&disk.identity.id, name_of("volume", Lookup::Owner(owner)));
        let operation = self.client.submit(Method::POST, &["storage-pools", self.pool()?, "volumes", "custom", volume, "snapshots"], None, Some(&json!({ "name": name }))).await?;
        Ok(Submission::new(format!("{volume}/{name}"), operation))
    }

    async fn delete_snapshot(&self, snapshot: &Observation<()>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (volume, name) = parts(&snapshot.identity.id)?;
        self.remove(&["storage-pools", self.pool()?, "volumes", "custom", volume, "snapshots", name]).await
    }
}

impl Project {
    pub(crate) async fn read_disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> {
        let (pool, name) = (self.pool()?, name_of("volume", lookup));
        let Some(VersionedResource { value: held, .. }) = self.client.find::<StorageVolume>(&["storage-pools", pool, "volumes", "custom", &name]).await? else { return Ok(None) };
        let owner = held.config.get(OWNER_KEY).and_then(|owner| owner.parse().ok());
        (!matches!(lookup, Lookup::Owner(expected) if owner != Some(expected))).ok_or_else(|| refused(&name, "the volume with the derived name has another owner"))?;
        let attached = join_all(held.used_by.iter().map(async |user| self.attachments(user, pool, &name).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let bytes = held.config.get("size").and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64());
        Ok(Some(Observation::new(&name, format!("{pool}/{name}"), owner, true, Disk { bytes, attached: attached.into_iter().flatten().collect() })))
    }

    async fn attachments(&self, user: &str, pool: &str, name: &str) -> Result<Vec<Attachment>, ProviderError> {
        let user = Url::parse("http://localhost").and_then(|root| root.join(user)).map_err(ProviderError::sdk(PROVIDER, "decode the volume's user"))?;
        let Some(machine) = user.path().strip_prefix("/1.0/instances/").filter(|machine| !machine.contains('/')) else { return Ok(Vec::new()) };
        let project = user.query_pairs().find(|(key, _)| key == "project").map_or_else(|| "default".to_owned(), |(_, project)| project.into_owned());
        (project == self.client.project()).ok_or_else(|| refused(name, "the volume is shared with another project"))?;
        let devices = self.native(Lookup::Id(machine)).await?.map_or_default(|held| held.value.expanded_devices);
        Ok(devices.into_iter().filter(|(_, device)| is_volume(device, pool, name)).map(|(label, _)| Attachment { machine: machine.to_owned(), interface: Some(label) }).collect())
    }

    async fn configure(&self, name: &str, (key, value): (&str, String)) -> Result<Option<Operation>, ProviderError> {
        let path = ["storage-pools", self.pool()?, "volumes", "custom", name];
        let VersionedResource { value: mut held, etag } = self.client.find::<StorageVolume>(&path).await?.ok_or_else(|| refused(name, "it does not exist"))?;
        held.config.insert(key.to_owned(), value);
        self.client.submit(Method::PUT, &path, etag, Some(&held)).await
    }

    async fn remove(&self, path: &[&str]) -> Result<Option<Operation>, ProviderError> { self.client.submit(Method::DELETE, path, None, None::<&Value>).await }

    fn pool(&self) -> Result<&str, ProviderError> { self.pool.as_deref().ok_or_else(|| refused("a storage volume", "select a storage pool")) }
}

fn parts(locator: &str) -> Result<(&str, &str), ProviderError> { locator.split_once('/').ok_or_else(|| refused(locator, "a snapshot is named by its volume and its own name")) }
