use core::{iter, net::IpAddr, num::NonZero};
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Client, Endpoint, Team, marked, network_tag, owner_tag};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Location, Lookup, Observation, Operation, Ownership, Provider, ProviderError, Refusal, Scope, Submission, present};

use super::{Change, DiskRetention, Machine, MachineDisk, Power, PowerState, Request};
use crate::hardware::Hardware;
use crate::health::{Event, EventKind, Monitor, Report};
use crate::logins::Logins;
use crate::orders::Orders;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: String,
    pub vpc: Option<String>,
    pub subnet: Option<String>,
    pub ipv6: bool,
    pub user: String,
}

#[derive(Deserialize)]
struct Droplet {
    id: NonZero<u64>,
    name: String,
    status: Status,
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

#[derive(Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Status {
    Active,
    Archive,
    New,
    Off,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

impl Status {
    const fn power(&self) -> PowerState {
        match self {
            Self::New => PowerState::Starting,
            Self::Active => PowerState::Running,
            Self::Off => PowerState::Stopped,
            Self::Archive | Self::Other(_) => PowerState::Unknown,
        }
    }
}

#[derive(Deserialize)]
struct Size {
    gpu_info: Option<Gpus>,
}

#[derive(Deserialize)]
pub(crate) struct RegionSlug {
    pub slug: String,
}

#[derive(Deserialize)]
struct Interface {
    #[serde(rename = "type")]
    reach: Reach,
    ip_address: IpAddr,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Reach {
    Public,
    #[serde(other)]
    Private,
}

#[derive(Deserialize)]
struct Action {
    status: ActionStatus,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ActionStatus {
    InProgress,
    #[serde(other)]
    Ended,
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

#[derive(Deserialize)]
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
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "droplets", listings: &[("droplets", &[]), ("droplets", &[("type", "gpus")])], tagged_as: Some("droplet") };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let droplet = PROVIDER.decode::<Droplet>(native)?;
        let power = droplet.status.power();
        let addresses = |reach: Reach| droplet.networks.values().flatten().filter(|interface| interface.reach == reach).map(|interface| interface.ip_address).unique().collect();
        let has_address = droplet.networks.values().any(|interfaces| !interfaces.is_empty());
        let is_ready = droplet.locked != Some(true) && (power == PowerState::Stopped || power == PowerState::Running && has_address);
        let data = droplet.volume_ids.into_iter().flatten().map(|volume| MachineDisk { id: Some(volume), retention: DiskRetention::Retain, boot: false, .. });
        let observed = Self {
            state: droplet.status.to_string(),
            power,
            size: Some(droplet.size_slug),
            hardware: Hardware { gpus: droplet.size.and_then(|size| size.gpu_info.map_or(Some(0), |gpus| gpus.count)), ..Hardware::sized(droplet.vcpus, droplet.memory) },
            disks: iter::once(MachineDisk { retention: DiskRetention::Delete, boot: true, .. }).chain(data).collect(),
            public: addresses(Reach::Public),
            private: addresses(Reach::Private),
            ..
        };
        let (id, owner) = (droplet.id.to_string(), marked(droplet.tags.iter().flatten()));
        let location = Location { region: Some(droplet.region.slug), zone: None };
        Ok(Observation { name: Some(droplet.name), location, ..Observation::new(id.clone(), id, owner, is_ready, observed) })
    }

    async fn find_order(team: &Team, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let listings = <Self as Kind<Team>>::ENDPOINT.listings.iter().map(|(collection, kind)| team.client.rows([*collection], kind.iter().copied().chain([("name", request.name)])));
        let named = stream::select_all(listings).and_then(|native| Self::observe(team, native));
        Lookup::Owner(owner).select(PROVIDER, named.boxed()).await
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        (request.boot.bytes.is_none() && request.boot.kind.is_none()).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the Droplet size fixes its boot disk")))?;
        let vpc = request.resolve_network_reference(PROVIDER, launch.vpc.as_deref(), |network| &network.network)?;
        let subnet = request.resolve_network_reference(PROVIDER, launch.subnet.as_deref(), |network| &network.subnet)?;
        (subnet.is_none() || vpc.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "a subnet needs its VPC"))?;
        let body = json!({
            "name": request.name,
            "region": team.region()?,
            "size": request.size.name(PROVIDER)?,
            "image": launch.image.parse::<u64>().map_or_else(|_| json!(launch.image), |id| json!(id)),
            "tags": iter::once(owner_tag(owner)).chain(vpc.map(network_tag)).collect::<Vec<_>>(),
            "ipv6": launch.ipv6,
            "user_data": request.user_data(&launch.user),
            "vpc_uuid": vpc,
            "subnet_uuid": subnet,
        });
        team.post(&["droplets"], body).await
    }

    async fn apply(team: &Team, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        let body = match change {
            Change::Power(Power::On) => json!({ "type": "power_on" }),
            Change::Power(Power::Off) => json!({ "type": "shutdown" }),
            Change::Power(Power::Cut) => json!({ "type": "power_off" }),
            Change::Resize(size) => json!({ "type": "resize", "size": size.name(PROVIDER)?, "disk": false }),
            Change::Retain(_) => return Err(PROVIDER.refuse(id, Refusal::Unsupported("a Droplet's boot disk goes with it and its volumes stay"))),
        };
        match team.act::<Self>(id, body).await {
            Ok(_) if matches!(change, Change::Power(Power::Off)) => Ok(None),
            Err(error) if error.status() == Some(StatusCode::UNPROCESSABLE_ENTITY) => Err(occupied(team, id).await.unwrap_or(error)),
            started => started.map(Some),
        }
    }
}

async fn occupied(team: &Team, id: &str) -> Option<ProviderError> {
    let actions = team.client.get::<Answer<Vec<Action>>>(["droplets", id, "actions"], &[]).await.ok()?.item;
    let Action { kind, .. } = actions.into_iter().find(|action| action.status == ActionStatus::InProgress)?;
    Some(PROVIDER.refuse(format_args!("Droplet {id}, on which the action {kind} runs"), Refusal::State("DigitalOcean changes it once that action ends")))
}

pub(crate) fn droplet_id(id: &str) -> Result<NonZero<u64>, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID")) }

pub(crate) async fn sizes(client: &Client) -> Result<Arc<[DropletSize]>, ProviderError> { client.cache.get("sizes", async || client.list::<DropletSize>(["sizes"], []).await.map(Arc::from)).await }

#[async_trait]
impl Monitor<Machine> for Team {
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

impl Logins<Machine> for Team {}

impl Orders<Machine> for Team {}
