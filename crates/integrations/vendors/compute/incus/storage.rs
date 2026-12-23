use core::num::NonZero;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use futures::future::join_all;
use reqwest::Method;
use reqwest::header::{HeaderValue, IF_MATCH};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;

use super::{Client, OWNERSHIP, OperationId};
use crate::account::Provider;
use crate::errors::{VendorsError, sdk};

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

impl VolumeSnapshot {
    pub(super) fn owner(&self) -> Option<Uuid> { self.name.strip_prefix("asset-").and_then(|attempt| attempt.parse().ok()) }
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

impl Client {
    pub async fn snapshot(&self, instance: &str, name: &str) -> Result<Option<Snapshot>, VendorsError> {
        self.named(&["instances", instance, "snapshots", name], name, |snapshot: &Snapshot| &snapshot.name).await.map(|held| held.map(|(snapshot, _)| snapshot))
    }

    pub async fn create_snapshot(&self, instance: &str, name: &str, stateful: bool) -> Result<OperationId, VendorsError> {
        #[derive(Serialize)]
        struct Create<'input> {
            name: &'input str,
            stateful: bool,
        }

        self.modify(self.request(Method::POST, &["instances", instance, "snapshots"])?.json(&Create { name, stateful })).await
    }

    pub async fn remove_snapshot(&self, instance: &str, name: &str) -> Result<OperationId, VendorsError> {
        self.modify(self.request(Method::DELETE, &["instances", instance, "snapshots", name])?).await
    }

    pub async fn volume(&self, pool: &str, name: &str) -> Result<Option<StorageVolume>, VendorsError> {
        self.named(&["storage-pools", pool, "volumes", "custom", name], name, |volume: &StorageVolume| &volume.name).await.map(|held| held.map(|(volume, _)| volume))
    }

    pub async fn volume_devices(&self, pool: &str, volume: &StorageVolume) -> Result<Vec<VolumeDevice>, VendorsError> {
        let devices = join_all(volume.used_by.iter().map(async |reference| {
            let endpoint = self.endpoint.join(reference).map_err(sdk(Provider::Incus, "decode the volume consumer URL"))?;
            let Some(mut path) = endpoint.path_segments() else { return Ok::<_, VendorsError>(Vec::new()) };
            match (path.next(), path.next(), path.next(), path.next()) {
                (Some("1.0"), Some("instances"), Some(name), None) if endpoint.origin() == self.endpoint.origin() => {
                    let project = endpoint.query_pairs().find(|(key, _)| key == "project").map_or_else(|| String::from("default"), |(_, value)| value.into_owned());
                    let client = Self::new(self.http.clone(), self.endpoint.clone(), &project)?;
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
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
        Ok(devices.into_iter().flatten().collect())
    }

    pub async fn create_volume(&self, pool: &str, name: &str, content_type: VolumeContent, size: Option<NonZero<u64>>, owner: Uuid) -> Result<Option<OperationId>, VendorsError> {
        self.create_named_volume((pool, name), content_type, size, owner, None).await
    }

    pub async fn create_volume_from_snapshot(
        &self,
        (pool, name): (&str, &str),
        content_type: VolumeContent,
        size: Option<NonZero<u64>>,
        owner: Uuid,
        source: VolumeSnapshotSource<'_>,
    ) -> Result<Option<OperationId>, VendorsError> {
        self.create_named_volume((pool, name), content_type, size, owner, Some(source)).await
    }

    async fn create_named_volume(
        &self,
        (pool, name): (&str, &str),
        content_type: VolumeContent,
        size: Option<NonZero<u64>>,
        owner: Uuid,
        source: Option<VolumeSnapshotSource<'_>>,
    ) -> Result<Option<OperationId>, VendorsError> {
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
            config: core::iter::once((OWNERSHIP, owner.to_string())).chain(size.map(|bytes| ("size", format!("{bytes}B")))).collect(),
            source: source.map(|source| CopyFrom { kind: "copy", pool: source.pool, name: format!("{}/{}", source.volume, source.snapshot) }),
        };
        self.submit(self.request(Method::POST, &["storage-pools", pool, "volumes", "custom"])?.json(&body)).await
    }

    pub async fn adopt_volume(&self, pool: &str, name: &str, owner: Uuid) -> Result<Option<OperationId>, VendorsError> {
        let route = ["storage-pools", pool, "volumes", "custom", name];
        let (held, etag) =
            self.named(&route, name, |volume: &StorageVolume| &volume.name).await?.ok_or_else(|| sdk(Provider::Incus, "adopt a volume")(format!("volume {pool}/{name} does not exist")))?;
        match held.config.get(OWNERSHIP) {
            Some(_) => owns_volume(&held, name, owner).map(|()| None),
            None => {
                let mut config = held.config;
                config.insert(OWNERSHIP.to_owned(), owner.to_string());
                self.update_volume(&route, etag, VolumeUpdate { config, description: held.description }).await
            }
        }
    }

    pub async fn resize_volume(&self, pool: &str, name: &str, size: NonZero<u64>, owner: Uuid) -> Result<Option<OperationId>, VendorsError> {
        let segments = ["storage-pools", pool, "volumes", "custom", name];
        let (held, etag) =
            self.named(&segments, name, |volume: &StorageVolume| &volume.name).await?.ok_or_else(|| sdk(Provider::Incus, "resize a volume")(format!("volume {pool}/{name} does not exist")))?;
        owns_volume(&held, name, owner)?;
        let observed = held
            .config
            .get("size")
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .parse::<ByteSize>()
                    .map(|capacity| capacity.as_u64())
                    .map_err(|reason| sdk(Provider::Incus, "resize a volume")(format!("could not parse size `{value}` for {pool}/{name}: {reason}")))
            })
            .transpose()?;
        match observed {
            Some(old) if old == size.get() => Ok(None),
            Some(old) if old > size.get() => Err(sdk(Provider::Incus, "resize a volume")(format!("refusing to shrink {pool}/{name} from {old} to {size} bytes"))),
            _ => {
                let mut config = held.config;
                config.insert("size".to_owned(), format!("{size}B"));
                self.update_volume(&segments, etag, VolumeUpdate { config, description: held.description }).await
            }
        }
    }

    pub async fn remove_volume(&self, pool: &str, name: &str, owner: Uuid) -> Result<Option<OperationId>, VendorsError> {
        let route = ["storage-pools", pool, "volumes", "custom", name];
        match self.named(&route, name, |volume: &StorageVolume| &volume.name).await? {
            Some((held, etag)) => {
                owns_volume(&held, name, owner)?;
                self.submit(if_match(self.request(Method::DELETE, &route)?, etag)).await
            }
            None => Ok(None),
        }
    }

    pub async fn volume_snapshot(&self, pool: &str, volume: &str, name: &str) -> Result<Option<VolumeSnapshot>, VendorsError> {
        self.named(&["storage-pools", pool, "volumes", "custom", volume, "snapshots", name], name, |snapshot: &VolumeSnapshot| &snapshot.name).await.map(|held| held.map(|(snapshot, _)| snapshot))
    }

    pub async fn create_volume_snapshot(&self, pool: &str, volume: &str, name: &str, volume_owner: Uuid) -> Result<OperationId, VendorsError> {
        #[derive(Serialize)]
        struct Create<'snapshot> {
            name: &'snapshot str,
        }

        let held = self.volume(pool, volume).await?.ok_or_else(|| sdk(Provider::Incus, "snapshot a volume")(format!("volume {pool}/{volume} does not exist")))?;
        owns_volume(&held, volume, volume_owner)?;
        self.modify(self.request(Method::POST, &["storage-pools", pool, "volumes", "custom", volume, "snapshots"])?.json(&Create { name })).await
    }

    pub async fn remove_volume_snapshot(&self, pool: &str, volume: &str, name: &str, owner: Uuid) -> Result<Option<OperationId>, VendorsError> {
        let path = ["storage-pools", pool, "volumes", "custom", volume, "snapshots", name];
        match self.named(&path, name, |snapshot: &VolumeSnapshot| &snapshot.name).await? {
            None => Ok(None),
            Some((held, revision)) if held.owner() == Some(owner) => self.submit(if_match(self.request(Method::DELETE, &path)?, revision)).await,
            Some(_) => Err(sdk(Provider::Incus, "match the snapshot owner")(format!("snapshot {pool}/{volume}/{name} does not belong to allocation {owner}"))),
        }
    }

    async fn update_volume(&self, route: &[&str], etag: Option<HeaderValue>, update: VolumeUpdate) -> Result<Option<OperationId>, VendorsError> {
        let etag = etag.ok_or_else(|| sdk(Provider::Incus, "update a volume")("the provider omitted the volume ETag"))?;
        let request = self.request(Method::PUT, route)?.header(IF_MATCH, etag).json(&update);
        self.submit(request).await
    }
}

fn if_match(request: reqwest::RequestBuilder, etag: Option<HeaderValue>) -> reqwest::RequestBuilder {
    match etag {
        Some(etag) => request.header(IF_MATCH, etag),
        None => request,
    }
}

fn owns_volume(volume: &StorageVolume, name: &str, owner: Uuid) -> Result<(), VendorsError> {
    (name == volume.name && volume.owner() == Some(owner)).then_some(()).ok_or_else(|| sdk(Provider::Incus, "match the volume owner")(format!("volume {name} does not belong to allocation {owner}")))
}
