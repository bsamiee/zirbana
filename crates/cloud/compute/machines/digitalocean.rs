use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::MIB;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team, marked, network_tag, owner_tag};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Location, Observation, Operation, Provider, ProviderError, Refusal, Replay, Submission};

use super::{Change, DiskRetention, Machine, MachineDisk, Power, PowerState, Request, user_data};
use crate::hardware::Hardware;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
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
    region: RegionSlug,
    size_slug: String,
    size: Option<Size>,
    vcpus: Option<u32>,
    memory: Option<u64>,
    networks: BTreeMap<String, Vec<Interface>>,
    volume_ids: Option<Vec<Uuid>>,
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Size {
    gpu_info: Option<Gpus>,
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
    const ENDPOINT: Endpoint = Endpoint { names: |_| &["droplets"], listings: &[("droplets", &[]), ("droplets", &[("type", "gpus")])], tagged_as: Some("droplet") };
    const REPLAY: Replay = Replay::Mark;

    async fn observe(_: &Team, _: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let droplet = PROVIDER.decode::<Droplet>(native)?;
        let power = match droplet.status.as_str() {
            "new" => PowerState::Starting,
            "active" => PowerState::Running,
            "off" => PowerState::Stopped,
            _ => PowerState::Unknown,
        };
        let addresses = |scope: &str| droplet.networks.values().flatten().filter(|interface| interface.scope == scope).map(|interface| interface.ip_address).unique().collect();
        let data = droplet.volume_ids.into_iter().flatten().map(|volume| MachineDisk { id: Some(volume.to_string()), interface: None, retention: DiskRetention::Retain, boot: false });
        let observed = Self {
            state: droplet.status,
            power,
            size: droplet.size_slug,
            hardware: Hardware {
                vcpus: droplet.vcpus.filter(|&cpus| cpus > 0),
                memory_bytes: droplet.memory.and_then(|memory| memory.checked_mul(MIB)),
                gpus: droplet.size.and_then(|size| size.gpu_info.map_or(Some(0), |gpus| gpus.count)),
                ..Hardware::default()
            },
            disks: iter::once(MachineDisk::ephemeral()).chain(data).collect(),
            interfaces: Vec::new(),
            public: addresses("public"),
            private: addresses("private"),
        };
        let (id, owner) = (droplet.id.to_string(), marked(droplet.tags.iter().flatten()));
        let location = Location { region: Some(droplet.region.slug), zone: None };
        Ok(Some(Observation { name: Some(droplet.name), location, ..Observation::new(id.clone(), id, owner, power.is_settled(), observed) }))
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
            Change::Retain(_) => return Err(PROVIDER.refuse(id, Refusal::Unsupported("a Droplet's boot disk goes with it and its volumes stay"))),
        };
        team.act::<Self>(id, body).await.map(Some)
    }
}

pub(crate) fn numeric(id: &str) -> Result<NonZero<u64>, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID")) }
