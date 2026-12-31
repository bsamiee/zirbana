use core::future::ready;
use core::{num::NonZero, str::FromStr};
use std::sync::Arc;

use bytesize::{GIB, MIB};
use futures::TryStreamExt;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::Deserialize;
use zirbana_accounts::azure::{Subscription, location_name};
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::{Hardware, architecture};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ResourceSku {
    pub name: String,
    pub resource_type: ResourceKind,
    pub tier: String,
    pub size: String,
    pub family: Option<String>,
    pub location_info: Vec<Zones>,
    pub restrictions: Vec<Restriction>,
    capabilities: Vec<Capability>,
}

impl ResourceSku {
    pub(crate) fn cores(&self) -> Option<u32> { self.capability("vCPUs").map(NonZero::get) }

    pub(crate) fn hardware(&self) -> Hardware {
        let memory = self.capability::<Decimal>("MemoryGB").and_then(|gibibytes| gibibytes.checked_mul(GIB.into())?.to_u64());
        Hardware {
            vcpus: self.capability("vCPUsAvailable").map(NonZero::get).or_else(|| self.cores()),
            memory_bytes: memory.filter(|&bytes| bytes > 0),
            gpus: self.optional("GPUs"),
            architectures: self.value("CpuArchitectureType").map(architecture).into_iter().collect(),
            ..Hardware::default()
        }
    }

    pub(crate) fn has_premium_storage(&self) -> bool { self.value("PremiumIO").is_some_and(|value| value.eq_ignore_ascii_case("true")) }

    pub(crate) fn temporary_disk(&self) -> Option<u64> { self.capability::<u64>("MaxResourceVolumeMB")?.checked_mul(MIB) }

    pub(crate) fn nvme_disks(&self) -> Option<u64> { self.optional::<u64>("NvmeDiskSizeInMiB")?.checked_mul(MIB) }

    fn value(&self, name: &str) -> Option<&str> { self.capabilities.iter().find(|capability| capability.name == name)?.value.as_deref() }

    pub(crate) fn capability<T: FromStr>(&self, name: &str) -> Option<T> { self.value(name)?.parse().ok() }

    fn optional<T: FromStr + Default>(&self, name: &str) -> Option<T> { self.value(name).map_or_else(|| Some(T::default()), |value| value.parse().ok()) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ResourceKind {
    VirtualMachines,
    Disks,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Zones {
    pub zones: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum Restriction {
    Zone {
        #[serde(rename = "restrictionInfo")]
        scope: Zones,
    },
    #[serde(other)]
    Location,
}

#[derive(Debug, Clone, Deserialize)]
struct Capability {
    name: String,
    value: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn skus(subscription: &Subscription, region: &str) -> Result<Arc<[ResourceSku]>, ProviderError> {
    let region = location_name(region);
    let read = async || {
        let mut url = subscription.resource_url(["providers", "Microsoft.Compute", "skus"], "2021-07-01")?;
        url.query_pairs_mut().append_pair("$filter", &format!("location eq '{region}'"));
        let skus = subscription.client.rows::<ResourceSku>(url).try_filter(|sku| ready(sku.resource_type != ResourceKind::Other));
        skus.try_collect::<Vec<_>>().await.map(Arc::<[_]>::from)
    };
    subscription.client.cache.get(&format!("{}/{region}", subscription.id.to_ascii_lowercase()), read).await
}

pub(crate) async fn sku(subscription: &Subscription, region: &str, size: &str) -> Result<ResourceSku, ProviderError> {
    let skus = skus(subscription, region).await?;
    skus.iter()
        .find(|sku| sku.resource_type == ResourceKind::VirtualMachines && sku.name.eq_ignore_ascii_case(size))
        .cloned()
        .ok_or_else(|| Provider::Azure.refuse(size, Refusal::Unsupported("the region lists no such VM size")))
}
