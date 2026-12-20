use core::num::NonZero;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use futures::future::try_join_all;
use reqwest::Method;
use reqwest::header::{HeaderValue, IF_MATCH};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;

use super::{IncusClient, IncusOperation, OWNERSHIP};
use crate::account::Provider;
use crate::compute::AllocationError;
use crate::error::{VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VolumeContent {
    Block,
    Filesystem,
}

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
pub struct StorageVolume {
    pub name: String,
    pub content_type: String,
    pub description: String,
    pub config: BTreeMap<String, String>,
    pub location: String,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    pub used_by: Vec<String>,
}

impl StorageVolume {
    #[must_use]
    pub fn owner(&self) -> Option<Uuid> { self.config.get(OWNERSHIP).and_then(|value| value.parse().ok()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeDevice {
    pub project: String,
    pub instance: String,
    pub slot: String,
}

#[derive(Debug, Clone, Copy)]
pub struct VolumeSnapshotSource<'source> {
    pub pool: &'source str,
    pub volume: &'source str,
    pub snapshot: &'source str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VolumeSnapshot {
    pub name: String,
    pub content_type: String,
}

#[derive(Serialize)]
struct VolumeUpdate {
    config: BTreeMap<String, String>,
    description: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    pub name: String,
    pub stateful: bool,
}

// --- [STORAGE] -------------------------------------------------------------------------

impl IncusClient {
    pub async fn snapshot(&self, instance: &str, name: &str) -> Result<Option<Snapshot>, VendorsError> {
        self.named(&["instances", instance, "snapshots", name], name, |snapshot: &Snapshot| &snapshot.name).await.map(|held| held.map(|(snapshot, _)| snapshot))
    }

    pub async fn create_snapshot(&self, instance: &str, name: &str, stateful: bool) -> Result<IncusOperation, AllocationError> {
        #[derive(Serialize)]
        struct Create<'input> {
            name: &'input str,
            stateful: bool,
        }

        self.modify(self.request(Method::POST, &["instances", instance, "snapshots"]).map_err(AllocationError::Rejected)?.json(&Create { name, stateful })).await
    }

    pub async fn remove_snapshot(&self, instance: &str, name: &str) -> Result<IncusOperation, AllocationError> {
        self.modify(self.request(Method::DELETE, &["instances", instance, "snapshots", name]).map_err(AllocationError::Rejected)?).await
    }

    pub async fn volume(&self, pool: &str, name: &str) -> Result<Option<StorageVolume>, VendorsError> {
        self.named(&["storage-pools", pool, "volumes", "custom", name], name, |volume: &StorageVolume| &volume.name).await.map(|held| held.map(|(volume, _)| volume))
    }

    pub async fn volume_devices(&self, pool: &str, volume: &StorageVolume) -> Result<Vec<VolumeDevice>, VendorsError> {
        let devices = try_join_all(volume.used_by.iter().map(async |reference| {
            let endpoint = self.endpoint.join(reference).map_err(sdk(Provider::Incus, "decode the volume consumer URL"))?;
            let Some(mut path) = endpoint.path_segments() else { return Ok::<_, VendorsError>(Vec::new()) };
            match (path.next(), path.next(), path.next(), path.next()) {
                (Some("1.0"), Some("instances"), Some(name), None) if endpoint.origin() == self.endpoint.origin() => {
                    let project = endpoint.query_pairs().find(|(key, _)| key == "project").map_or_else(|| String::from("default"), |(_, value)| value.into_owned());
                    let client = Self::new(self.http.clone(), self.endpoint.clone(), project.clone())?;
                    let (instance, _) = client.instance(name).await?.ok_or_else(|| sdk(Provider::Incus, "read the volume consumer")(format!("{project}/{name} no longer exists")))?;
                    Ok(instance
                        .expanded_devices
                        .into_iter()
                        .filter(|(_, device)| super::device::volume_device(device, pool, &volume.name))
                        .map(|(slot, _)| VolumeDevice { project: project.clone(), instance: name.to_owned(), slot })
                        .collect())
                }
                _ => Ok(Vec::new()),
            }
        }))
        .await?;
        Ok(devices.into_iter().flatten().collect())
    }

    pub async fn create_volume(&self, pool: &str, name: &str, content_type: VolumeContent, size: Option<NonZero<u64>>, owner: Uuid) -> Result<Option<IncusOperation>, AllocationError> {
        self.create_named_volume((pool, name), content_type, size, owner, None).await
    }

    pub async fn create_volume_from_snapshot(
        &self,
        (pool, name): (&str, &str),
        content_type: VolumeContent,
        size: Option<NonZero<u64>>,
        owner: Uuid,
        source: VolumeSnapshotSource<'_>,
    ) -> Result<Option<IncusOperation>, AllocationError> {
        self.create_named_volume((pool, name), content_type, size, owner, Some(source)).await
    }

    async fn create_named_volume(
        &self,
        (pool, name): (&str, &str),
        content_type: VolumeContent,
        size: Option<NonZero<u64>>,
        owner: Uuid,
        source: Option<VolumeSnapshotSource<'_>>,
    ) -> Result<Option<IncusOperation>, AllocationError> {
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
            content_type: VolumeContent,
            #[serde(rename = "type")]
            kind: &'static str,
            config: BTreeMap<&'static str, String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            source: Option<CopyFrom<'input>>,
        }

        let body = Create {
            name,
            content_type,
            kind: "custom",
            config: [(OWNERSHIP, owner.to_string())].into_iter().chain(size.map(|bytes| ("size", format!("{bytes}B")))).collect(),
            source: source.map(|source| CopyFrom { kind: "copy", pool: source.pool, name: format!("{}/{}", source.volume, source.snapshot) }),
        };
        self.submit(self.request(Method::POST, &["storage-pools", pool, "volumes", "custom"]).map_err(AllocationError::Rejected)?.json(&body)).await
    }

    pub async fn adopt_volume(&self, pool: &str, name: &str, owner: Uuid) -> Result<Option<IncusOperation>, AllocationError> {
        let route = ["storage-pools", pool, "volumes", "custom", name];
        let (held, etag) = self
            .named(&route, name, |volume: &StorageVolume| &volume.name)
            .await
            .map_err(AllocationError::Rejected)?
            .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Incus, "adopt a volume")(format!("volume {pool}/{name} does not exist"))))?;
        match held.config.get(OWNERSHIP) {
            Some(_) => owns_volume(&held, name, owner).map(|()| None).map_err(AllocationError::Rejected),
            None => {
                let mut config = held.config;
                config.insert(OWNERSHIP.to_owned(), owner.to_string());
                self.update_volume(&route, etag, VolumeUpdate { config, description: held.description }).await
            }
        }
    }

    pub async fn resize_volume(&self, pool: &str, name: &str, size: NonZero<u64>, owner: Uuid) -> Result<Option<IncusOperation>, AllocationError> {
        let segments = ["storage-pools", pool, "volumes", "custom", name];
        let (held, etag) = self
            .named(&segments, name, |volume: &StorageVolume| &volume.name)
            .await
            .map_err(AllocationError::Rejected)?
            .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Incus, "resize a volume")(format!("volume {pool}/{name} does not exist"))))?;
        owns_volume(&held, name, owner).map_err(AllocationError::Rejected)?;
        let observed = held.config.get("size").and_then(|value| value.parse::<ByteSize>().ok()).map(|value| value.as_u64());
        match observed {
            Some(old) if old == size.get() => Ok(None),
            Some(old) if old > size.get() => Err(AllocationError::Rejected(sdk(Provider::Incus, "resize a volume")(format!("refusing to shrink {pool}/{name} from {old} to {size} bytes")))),
            _ => {
                let mut config = held.config;
                config.insert("size".to_owned(), format!("{size}B"));
                self.update_volume(&segments, etag, VolumeUpdate { config, description: held.description }).await
            }
        }
    }

    pub async fn remove_volume(&self, pool: &str, name: &str, owner: Uuid) -> Result<Option<IncusOperation>, AllocationError> {
        match self.volume(pool, name).await.map_err(AllocationError::Rejected)? {
            Some(held) => {
                owns_volume(&held, name, owner).map_err(AllocationError::Rejected)?;
                self.submit(self.request(Method::DELETE, &["storage-pools", pool, "volumes", "custom", name]).map_err(AllocationError::Rejected)?).await
            }
            None => Ok(None),
        }
    }

    pub async fn volume_snapshot(&self, pool: &str, volume: &str, name: &str) -> Result<Option<VolumeSnapshot>, VendorsError> {
        self.named(&["storage-pools", pool, "volumes", "custom", volume, "snapshots", name], name, |snapshot: &VolumeSnapshot| &snapshot.name).await.map(|held| held.map(|(snapshot, _)| snapshot))
    }

    pub async fn create_volume_snapshot(&self, pool: &str, volume: &str, name: &str, volume_owner: Uuid) -> Result<IncusOperation, AllocationError> {
        #[derive(Serialize)]
        struct Create<'snapshot> {
            name: &'snapshot str,
        }

        let held = self
            .volume(pool, volume)
            .await
            .map_err(AllocationError::Rejected)?
            .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Incus, "snapshot a volume")(format!("volume {pool}/{volume} does not exist"))))?;
        owns_volume(&held, volume, volume_owner).map_err(AllocationError::Rejected)?;
        self.modify(self.request(Method::POST, &["storage-pools", pool, "volumes", "custom", volume, "snapshots"]).map_err(AllocationError::Rejected)?.json(&Create { name })).await
    }

    pub async fn remove_volume_snapshot(&self, pool: &str, volume: &str, name: &str, volume_owner: Uuid) -> Result<Option<IncusOperation>, AllocationError> {
        match self.volume(pool, volume).await.map_err(AllocationError::Rejected)? {
            None => Ok(None),
            Some(held) => {
                owns_volume(&held, volume, volume_owner).map_err(AllocationError::Rejected)?;
                match self.volume_snapshot(pool, volume, name).await.map_err(AllocationError::Rejected)? {
                    Some(_) => self.modify(self.request(Method::DELETE, &["storage-pools", pool, "volumes", "custom", volume, "snapshots", name]).map_err(AllocationError::Rejected)?).await.map(Some),
                    None => Ok(None),
                }
            }
        }
    }

    async fn update_volume(&self, route: &[&str], etag: Option<HeaderValue>, update: VolumeUpdate) -> Result<Option<IncusOperation>, AllocationError> {
        let etag = etag.ok_or_else(|| AllocationError::Rejected(sdk(Provider::Incus, "update a volume")("the provider omitted the volume ETag")))?;
        let request = self.request(Method::PUT, route).map_err(AllocationError::Rejected)?.header(IF_MATCH, etag).json(&update);
        self.submit(request).await
    }
}

fn owns_volume(volume: &StorageVolume, name: &str, owner: Uuid) -> Result<(), VendorsError> {
    (name == volume.name && volume.owner() == Some(owner)).then_some(()).ok_or_else(|| sdk(Provider::Incus, "match the volume owner")(format!("volume {name} does not belong to allocation {owner}")))
}
