use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{StreamExt, TryFutureExt, future, stream, stream::BoxStream};
use jiff::Timestamp;
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Scope};

use super::{Allowance, Order};
use crate::addresses::AddressFamily;
use crate::machines::digitalocean::{PROVIDER, sizes};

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
    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let (account, limits, demands) = future::join3(self.account(), limits(&self.client), demands(&self.client, order)).await;
            let (limits, demands) = (limits?, demands?);
            let scope = QuotaScope { provider: PROVIDER, account: account?.ok_or_else(|| ProviderError::incomplete(PROVIDER, order))?, region: None };
            let quota = move |(resource, used, required): (&str, u64, u64)| {
                let limit = limits.iter().find(|limit| limit.resource == resource).map(|limit| limit.allowed);
                scope.quota(resource, Some(used), limit, Some(required), at)
            };
            Ok::<_, ProviderError>(stream::iter(demands).map(quota))
        };
        read.try_flatten_stream().boxed()
    }
}

async fn limits(client: &Client) -> Result<Arc<[Limit]>, ProviderError> { client.cache.get("limits", async || client.list::<Limit>(["account", "resource_limits"], []).await.map(Arc::from)).await }

async fn demands(client: &Client, order: Order<'_>) -> Result<Vec<(&'static str, u64, u64)>, ProviderError> {
    let (resource, collection, kind) = match order {
        Order::Server(machine) => {
            let (name, sizes) = (machine.size.name(PROVIDER)?, sizes(client).await?);
            let has_gpus = sizes.iter().any(|droplet| droplet.slug == name && droplet.gpu_info.is_some());
            if has_gpus { ("droplet_gpu_count", "droplets", Some("gpus")) } else { ("droplet_count", "droplets", Some("droplets")) }
        }
        Order::Address(AddressFamily::Ipv4) => ("floating_ip_count", "reserved_ips", None),
        Order::Address(AddressFamily::Ipv6(_)) => ("floating_ip_reserved_ipv6_count", "reserved_ipv6", None),
        Order::Disk(disk) => {
            let volumes = client.list::<Volume>(["volumes"], []).await?;
            let gibibytes = volumes.iter().map(|volume| volume.size_gigabytes).sum::<u64>();
            let count = disk.current.is_none().then_some(("volume_count", volumes.len() as u64, 1));
            return Ok(count.into_iter().chain([("volume_global_capacity_bytes", gibibytes.saturating_mul(GIB), disk.added_gibibytes().saturating_mul(GIB))]).collect());
        }
        Order::Snapshot | Order::Image | Order::PublicAddress => return Ok(Vec::new()),
    };
    let query = kind.map(|kind| ("type", kind)).into_iter().chain([("per_page", "1")]).collect::<Vec<_>>();
    client.get::<Counted>([collection], &query).await.map(|page| vec![(resource, page.meta.total, 1)])
}
