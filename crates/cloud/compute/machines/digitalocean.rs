use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team, marked, network_tag, owner_tag};
use zirbana_accounts::{Kind, Location, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Change, DiskRetention, Machine, MachineDisk, Power, PowerState, Request, user_data};
use crate::hardware::Hardware;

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

#[derive(Deserialize)]
struct Droplet {
    id: NonZero<u64>,
    name: String,
    status: String,
    locked: Option<bool>,
    region: RegionSlug,
    size_slug: String,
    size: Option<Size>,
    vcpus: Option<u32>,
    memory: Option<u64>,
    disk_info: Option<Vec<OwnDisk>>,
    networks: BTreeMap<String, Vec<Interface>>,
    volume_ids: Option<Vec<String>>,
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Size {
    gpu_info: Option<Gpus>,
}

#[derive(Deserialize)]
struct OwnDisk {
    #[serde(rename = "type")]
    role: String,
}

#[derive(Deserialize)]
pub(crate) struct Gpus {
    pub count: Option<u32>,
}

#[derive(Deserialize)]
pub(crate) struct RegionSlug {
    pub slug: String,
}

#[derive(Deserialize)]
struct Interface {
    #[serde(rename = "type")]
    scope: String,
    ip_address: IpAddr,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Machine {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "droplets", listings: &[("droplets", &[]), ("droplets", &[("type", "gpus")])], tagged_as: Some("droplet") };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let droplet = PROVIDER.decode::<Droplet>(native)?;
        let power = match (droplet.status.as_str(), droplet.locked) {
            ("new", _) => PowerState::Starting,
            ("active", _) => PowerState::Running,
            ("off", Some(true)) => PowerState::Stopping,
            ("off", _) => PowerState::Stopped,
            _ => PowerState::Unknown,
        };
        let addresses = |scope: &str| droplet.networks.values().flatten().filter(|interface| interface.scope == scope).map(|interface| interface.ip_address).unique().collect();
        let is_ready = power.is_settled() && droplet.networks.values().any(|interfaces| !interfaces.is_empty());
        let scratch = droplet.disk_info.into_iter().flatten().filter(|disk| disk.role == "scratch").map(|_| MachineDisk { boot: false, ..MachineDisk::ephemeral() });
        let data = droplet.volume_ids.into_iter().flatten().map(|volume| MachineDisk { id: Some(volume), interface: None, retention: DiskRetention::Retain, boot: false });
        let observed = Self {
            state: droplet.status,
            power,
            size: droplet.size_slug,
            hardware: Hardware { gpus: droplet.size.and_then(|size| size.gpu_info.map_or(Some(0), |gpus| gpus.count)), ..Hardware::sized(droplet.vcpus, droplet.memory) },
            disks: iter::once(MachineDisk::ephemeral()).chain(scratch).chain(data).collect(),
            interfaces: Vec::new(),
            public: addresses("public"),
            private: addresses("private"),
        };
        let (id, owner) = (droplet.id.to_string(), marked(droplet.tags.iter().flatten()));
        let location = Location { region: Some(droplet.region.slug), zone: None };
        Ok(Observation { name: Some(droplet.name), location, ..Observation::new(id.clone(), id, owner, is_ready, observed) })
    }

    async fn recover(team: &Team, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        let listings = <Self as Kind<Team>>::ENDPOINT.listings.iter().map(|(collection, kind)| team.client.rows([*collection], kind.iter().copied().chain([("name", request.name)])));
        let named = stream::select_all(listings).and_then(|native| Self::observe(team, native));
        Lookup::Owner(owner).select(PROVIDER, named.boxed()).await
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        (request.boot.bytes.is_none() && request.boot.kind.is_none()).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the Droplet size fixes its boot disk")))?;
        let vpc = request.joins(PROVIDER, launch.vpc.as_deref(), |network| &network.network)?;
        let subnet = request.joins(PROVIDER, launch.subnet.as_deref(), |network| &network.subnet)?;
        (subnet.is_none() || vpc.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "a subnet needs its VPC"))?;
        let body = json!({
            "name": request.name,
            "region": team.region()?,
            "size": request.size.name(PROVIDER)?,
            "image": launch.image.parse::<u64>().map_or_else(|_| json!(launch.image), |id| json!(id)),
            "tags": iter::once(owner_tag(owner)).chain(vpc.map(network_tag)).collect::<Vec<_>>(),
            "ipv6": launch.ipv6,
            "user_data": user_data("root", request.public_key),
            "vpc_uuid": vpc,
            "subnet_uuid": subnet,
        });
        team.post::<Self>(&["droplets"], body).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let body = match change {
            Change::Power(Power::On) => json!({ "type": "power_on" }),
            Change::Power(Power::Off) => json!({ "type": "shutdown" }),
            Change::Power(Power::Cut) => json!({ "type": "power_off" }),
            Change::Resize(size) => json!({ "type": "resize", "size": size.name(PROVIDER)?, "disk": false }),
            Change::Retain(_) => return Err(PROVIDER.refuse(id, Refusal::Unsupported("a Droplet's own disks go with it and its volumes stay"))),
        };
        let started = team.act::<Self>(id, body).await?;
        Ok((!matches!(change, Change::Power(Power::Off))).then_some(started))
    }
}

pub(crate) fn numeric(id: &str) -> Result<NonZero<u64>, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID")) }
