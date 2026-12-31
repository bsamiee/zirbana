use core::{future::ready, iter, net::IpAddr, num::NonZero};
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, DROPLETS, Endpoint, Team, marked, network_tag, owner_tag};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Location, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, present};

use super::{AddressScope, BootDisk, Change, DiskRetention, Machine, MachineDisk, Power, PowerState, Request};
use crate::accounts::{Compute, Suppliers};
use crate::hardware::Hardware;
use crate::health::{Event, EventKind, Report};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: String,
    pub vpc: Option<String>,
    pub subnet: Option<String>,
    pub ipv6: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Droplet {
    id: NonZero<u64>,
    name: String,
    status: String,
    locked: Option<bool>,
    region: RegionSlug,
    size_slug: String,
    size: Option<Size>,
    vcpus: Option<u32>,
    memory: Option<u64>,
    networks: BTreeMap<String, Vec<Interface>>,
    volume_ids: Option<Vec<String>>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct Size {
    gpu_info: Option<Gpus>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RegionSlug {
    pub slug: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Interface {
    #[serde(rename = "type")]
    scope: AddressScope,
    ip_address: IpAddr,
}

#[derive(Deserialize)]
pub(crate) struct DropletSize {
    pub slug: String,
    pub available: bool,
    pub regions: Vec<String>,
    pub vcpus: u32,
    pub memory: u64,
    pub disk: u64,
    pub gpu_info: Option<Gpus>,
    pub price_hourly: Decimal,
    pub price_monthly: Decimal,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Gpus {
    pub count: Option<u32>,
}

#[derive(Deserialize)]
struct Reclaim {
    droplet_id: NonZero<u64>,
    estimated_reclaim_at: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Machine {
    type Native = Droplet;

    const ENDPOINT: Endpoint = DROPLETS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    fn observe(_: &Team, droplet: Droplet, (): &()) -> Result<Observation<Self>, ProviderError> {
        let power = match droplet.status.as_str() {
            "new" => PowerState::Starting,
            "active" => PowerState::Running,
            "off" => PowerState::Stopped,
            _ => PowerState::Unknown,
        };
        let addresses = |scope: AddressScope| droplet.networks.values().flatten().filter(|interface| interface.scope == scope).map(|interface| interface.ip_address).unique().collect();
        let is_addressed = power != PowerState::Running || droplet.networks.values().any(|interfaces| !interfaces.is_empty());
        let condition = if droplet.locked != Some(true) && is_addressed { power.into() } else { Condition::Pending };
        let data = droplet.volume_ids.into_iter().flatten().map(|volume| MachineDisk { id: Some(volume), retention: DiskRetention::Retain, boot: false, .. });
        let observed = Self {
            state: droplet.status,
            power,
            size: Some(droplet.size_slug),
            hardware: Hardware { gpus: droplet.size.and_then(|size| size.gpu_info.map_or(Some(0), |gpus| gpus.count)), ..Hardware::sized(droplet.vcpus, droplet.memory) },
            disks: iter::once(MachineDisk { retention: DiskRetention::Delete, boot: true, .. }).chain(data).collect(),
            public: addresses(AddressScope::Public),
            private: addresses(AddressScope::Private),
            ..
        };
        let (id, owner) = (droplet.id.to_string(), marked(droplet.tags.iter().flatten()));
        let location = Location { region: Some(droplet.region.slug), zone: None };
        Ok(Observation { name: Some(droplet.name), location, ..Observation::new(id.clone(), id, owner, condition, observed) })
    }

    async fn find_order(team: &Team, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let listings = <Self as Kind<Team>>::ENDPOINT.listings.iter().map(|(collection, kind)| team.client.rows([*collection], kind.iter().copied().chain([("name", request.name)])));
        let named = stream::select_all(listings).and_then(|droplet: Droplet| ready(Self::observe(team, droplet, &())));
        Lookup::Owner(owner).select(PROVIDER, named.boxed()).await
    }

    fn check(team: &Team, request: &Request<'_>) -> Result<(), ProviderError> { order(team, request, Owner::NOBODY).map(drop) }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { team.post(&["droplets"], order(team, &request, owner)?).await }

    async fn apply(team: &Team, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = &machine.identity.id;
        let body = match change {
            Change::Power(Power::On) => json!({ "type": "power_on" }),
            Change::Power(Power::Off) => json!({ "type": "shutdown" }),
            Change::Power(Power::Cut) => json!({ "type": "power_off" }),
            Change::Resize(size) => json!({ "type": "resize", "size": size.name(PROVIDER)?, "disk": false }),
            Change::Retain(_) => return Err(PROVIDER.refuse(id, Refusal::Unsupported("a Droplet's boot disk goes with it and its volumes stay"))),
        };
        let started = team.act::<Self>(id, body).await?;
        Ok(if matches!(change, Change::Power(Power::Off)) { Operation::default() } else { started })
    }
}

fn order(team: &Team, request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    let launch = request.launch::<Launch>(PROVIDER)?;
    (request.boot == BootDisk::default()).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the Droplet size fixes its boot disk")))?;
    let (vpc, subnet) = request.networks(PROVIDER, launch.vpc.as_deref(), launch.subnet.as_deref())?;
    (subnet.is_none() || vpc.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "a subnet needs its VPC"))?;
    Ok(json!({
        "name": request.name,
        "region": team.region()?,
        "size": request.size.name(PROVIDER)?,
        "image": launch.image.parse::<u64>().map_or_else(|_| json!(launch.image), |id| json!(id)),
        "tags": iter::once(owner_tag(owner)).chain(vpc.map(network_tag)).collect::<Vec<_>>(),
        "ipv6": launch.ipv6,
        "user_data": request.user_data(),
        "vpc_uuid": vpc,
        "subnet_uuid": subnet,
    }))
}

pub(crate) fn droplet_id(id: &str) -> Result<NonZero<u64>, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID")) }

pub(crate) async fn sizes(client: &Client) -> Result<Arc<[DropletSize]>, ProviderError> { client.cache.get("sizes", async || client.list::<DropletSize>(["sizes"], []).await.map(Arc::from)).await }

#[async_trait]
impl Compute for Team {
    fn suppliers(&self) -> Suppliers<'_> { Suppliers { disks: Some(self), snapshots: Some(self), images: Some(self), addresses: Some(self) } }

    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let droplet = droplet_id(&machine.identity.id)?;
        let reclaims = present(self.client.list::<Reclaim>(["reports", "droplet_pending_reclaim"], []).await)?.unwrap_or_default();
        let announced = reclaims.into_iter().filter(|reclaim| reclaim.droplet_id == droplet);
        let events =
            announced.map(|reclaim| Event { kind: EventKind::Retirement, description: Some("DigitalOcean takes the spot Droplet back".to_owned()), starts: Some(reclaim.estimated_reclaim_at), .. });
        let events = events.collect::<Vec<_>>();
        Ok(Report { events: (!events.is_empty()).then_some(events), .. })
    }
}
