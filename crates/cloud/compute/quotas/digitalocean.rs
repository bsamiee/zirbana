use async_trait::async_trait;
use bytesize::GIB;
use futures::future;
use jiff::Timestamp;
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{ProviderError, Scope};

use super::{Allowance, Order, Quota, QuotaScope};
use crate::addresses::AddressFamily;
use crate::machines::digitalocean::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize)]
struct Limit {
    resource: String,
    #[serde(rename = "limit")]
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    allowed: u64,
}

#[derive(Deserialize)]
struct Counted {
    meta: Total,
}

#[derive(Deserialize)]
struct Total {
    total: u64,
}

#[derive(Deserialize)]
struct Volume {
    size_gigabytes: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Team {
    async fn quotas(&self, order: Order<'_>, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (account, limits, demands) = future::join3(self.account(), self.client.list::<Limit>(["account", "resource_limits"], []), demands(&self.client, order)).await;
        let limits = limits?;
        let scope = QuotaScope { provider: PROVIDER, account: account?.ok_or_else(|| ProviderError::incomplete(PROVIDER, order))?, region: None };
        let limit = |resource: &str| limits.iter().find(|row| row.resource == resource).map(|row| row.allowed);
        Ok(demands?.into_iter().map(|(resource, used, required)| scope.quota(resource, Some(used), limit(resource), Some(required))).collect())
    }
}

async fn demands(client: &Client, order: Order<'_>) -> Result<Vec<(&'static str, u64, u64)>, ProviderError> {
    let (resource, collection, kind) = match order {
        Order::Machine(size) if size.name(PROVIDER)?.starts_with("gpu-") => ("droplet_gpu_count", "droplets", Some("gpus")),
        Order::Machine(_) => ("droplet_count", "droplets", Some("droplets")),
        Order::Address(AddressFamily::Ipv4) => ("floating_ip_count", "reserved_ips", None),
        Order::Address(AddressFamily::Ipv6(_)) => ("floating_ip_reserved_ipv6_count", "reserved_ipv6", None),
        Order::Disk(disk) => {
            let volumes = client.list::<Volume>(["volumes"], []).await?;
            let gibibytes = volumes.iter().map(|volume| volume.size_gigabytes).sum::<u64>();
            return Ok(vec![("volume_count", volumes.len() as u64, 1), ("volume_global_capacity_bytes", gibibytes.saturating_mul(GIB), disk.bytes.get())]);
        }
        Order::Snapshot => return Ok(Vec::new()),
    };
    let query = kind.map(|kind| ("type", kind)).into_iter().chain([("per_page", "1")]).collect::<Vec<_>>();
    client.get::<Counted>([collection], &query).await.map(|listed| vec![(resource, listed.meta.total, 1)])
}
