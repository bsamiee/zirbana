use core::future::ready;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{PUBLIC_ADDRESSES, Reference, Resource as Native, ResourceType, Revision, Subscription};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Kind, Natives, Observation, Operation, ProviderError, Refusal, Submission};

use super::{NETWORKS, PROVIDER, observed, parent, rewrite, sibling, unsettled};
use crate::networks::named;
use crate::resources::{NatGateway, State, TimeoutSeconds, Translation};
use crate::topology::NatSpec;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const NAT_GATEWAYS: ResourceType = ResourceType { name: "natGateways", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gateway {
    provisioning_state: Option<PollerStatus>,
    idle_timeout_in_minutes: Option<NonZero<u32>>,
    #[serde(default)]
    public_ip_addresses: Vec<Reference>,
    #[serde(default)]
    public_ip_prefixes: Vec<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_supported(prefix: IpNet, nat: &NatSpec) -> bool {
    let TimeoutSeconds { tcp, udp, icmp } = nat.timeouts;
    let is_timed = udp.or(icmp).is_none() && tcp.is_none_or(|tcp| (240..=7_200).contains(&tcp.get()) && tcp.get().is_multiple_of(60));
    is_timed && nat.size.is_none() && nat.uplink.is_none_or(|uplink| uplink == prefix) && nat.addresses.len() <= 16
}

#[async_trait]
impl Kind<Subscription> for NatGateway {
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = NAT_GATEWAYS;

    fn id(account: &Subscription, _: &Translation<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling(account, NAT_GATEWAYS, owner).map(Some) }

    async fn observe(account: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> {
        let Gateway { provisioning_state, idle_timeout_in_minutes, public_ip_addresses, public_ip_prefixes } = native.decode()?;
        let state = unsettled(provisioning_state.as_ref()).unwrap_or(if public_ip_addresses.is_empty() && public_ip_prefixes.is_empty() { State::Stale } else { State::Active });
        let tcp = idle_timeout_in_minutes.and_then(|minutes| minutes.checked_mul(NonZero::new(60)?));
        let timeouts = TimeoutSeconds { tcp, ..TimeoutSeconds::default() };
        let found = observed(native, Self { state, size: None, placements: BTreeSet::new(), addresses: BTreeSet::new(), timeouts })?;
        let own = found.owning_request().filter(|_| state == State::Stale).map(|owner| own_address(&found.identity.id, owner));
        let held = join_all(public_ip_addresses.iter().filter_map(|held| held.id.as_deref()).chain(own.as_deref()).map(|id| account.fetch(PUBLIC_ADDRESSES, id))).await;
        let addresses = held.into_iter().filter_map(Result::transpose).filter_map_ok(|held| address(&held)).collect::<Result<_, _>>()?;
        Ok(Observation { ready: found.ready && state == State::Active, ..found.map(|gateway| Self { addresses, ..gateway }) })
    }

    async fn create(account: &Subscription, wanted: Translation<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let properties = json!({ "idleTimeoutInMinutes": minutes(wanted.timeouts), "publicIpAddresses": references(account, wanted.addresses).await? });
        account.put::<Self>(&named(owner), owner, json!({ "sku": { "name": "Standard" }, "zones": account.zones(), "properties": properties })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &Translation<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match (found.observed.state, wanted.addresses.is_empty()) {
            (State::Stale, true) => {
                let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(id, "its public IP address needs an owner"))?;
                let own = own_address(id, owner);
                match account.fetch(PUBLIC_ADDRESSES, &own).await? {
                    Some(_) => configure(account, id, wanted, &[json!({ "id": own })], attempt).await,
                    None => {
                        let properties = json!({ "publicIPAllocationMethod": "Static", "publicIPAddressVersion": "IPv4" });
                        let body = account.tracked(owner, json!({ "sku": { "name": "Standard" }, "zones": account.zones(), "properties": properties }))?;
                        account.client.change(Method::Put, &account.url(PUBLIC_ADDRESSES, &own)?, Some(Revision::New), attempt, Some(&stated(body))).await
                    }
                }
            }
            (State::Stale, false) => configure(account, id, wanted, &references(account, wanted.addresses).await?, attempt).await,
            _ => configure(account, id, wanted, &[], attempt).await,
        }
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let own = found.owning_request().map(|owner| own_address(&found.identity.id, owner));
        let bought = OptionFuture::from(own.as_deref().map(|own| account.fetch(PUBLIC_ADDRESSES, own))).await.transpose()?.flatten();
        match bought {
            None => account.erase(NAT_GATEWAYS, found, attempt).await,
            Some(bought) if found.observed.state == State::Stale => {
                let url = account.url(PUBLIC_ADDRESSES, bought.path()?)?;
                account.client.change(Method::Delete, &url, bought.etag.as_deref().map(Revision::Match), attempt, None::<&Value>).await
            }
            Some(_) => {
                let change = |native: &mut Native<Value>| ["publicIpAddresses", "publicIpPrefixes"].into_iter().try_for_each(|field| rewrite(native, field, |_| Ok(Vec::new())));
                account.edit(NAT_GATEWAYS, &found.identity.id, attempt, change).await
            }
        }
    }
}

fn own_address(gateway: &str, owner: Uuid) -> String { format!("{}/{}/{}", parent(gateway), PUBLIC_ADDRESSES.name.to_ascii_lowercase(), named(owner)) }

fn minutes(timeouts: TimeoutSeconds) -> Option<u32> { timeouts.tcp.map(|tcp| tcp.get() / 60) }

fn address(native: &Native<Value>) -> Option<Ipv4Addr> { native.properties.as_ref()?["ipAddress"].as_str()?.parse().ok() }

async fn configure(account: &Subscription, id: &str, wanted: &Translation<'_>, added: &[Value], attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let change = |native: &mut Native<Value>| {
        let settings = native.properties.get_or_insert_default();
        minutes(wanted.timeouts).into_iter().for_each(|minutes| settings["idleTimeoutInMinutes"] = minutes.into());
        rewrite(native, "publicIpAddresses", |held| Ok(held.iter().map(|held| json!(held)).chain(added.iter().cloned()).collect()))
    };
    account.edit(NAT_GATEWAYS, id, attempt, change).await
}

async fn references(account: &Subscription, addresses: &BTreeSet<Ipv4Addr>) -> Result<Vec<Value>, ProviderError> {
    let listed = stream::iter((!addresses.is_empty()).then(|| account.resources::<Value>(PUBLIC_ADDRESSES))).flatten();
    let held = listed.try_filter_map(|native| ready(Ok(address(&native).zip(native.id)))).try_collect::<BTreeMap<_, _>>().await?;
    addresses.iter().map(|ip| held.get(ip).map(|id| json!({ "id": id })).ok_or_else(|| PROVIDER.refuse(ip, Refusal::Absent))).collect()
}
