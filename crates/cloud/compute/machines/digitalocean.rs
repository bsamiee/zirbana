use core::iter;
use core::net::IpAddr;
use core::num::NonZero;

use async_trait::async_trait;
use bytesize::MIB;
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Team, network_tag};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Submission, Supplier};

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

// --- [ANSWERS]

#[derive(Deserialize)]
struct Single {
    droplet: Droplet,
    links: Option<Links>,
}

#[serde_as]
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
    networks: Networks,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    volume_ids: Vec<Uuid>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    tags: Vec<String>,
}

impl Droplet {
    fn power(&self) -> PowerState {
        match self.status.as_str() {
            "new" => PowerState::Starting,
            "active" => PowerState::Running,
            "off" => PowerState::Stopped,
            _ => PowerState::Unknown,
        }
    }
}

impl From<Droplet> for Observation<Machine> {
    fn from(droplet: Droplet) -> Self {
        let (id, power, owner) = (droplet.id.to_string(), droplet.power(), marked(&droplet.tags));
        let networks = droplet.networks.v4.into_iter().chain(droplet.networks.v6).collect::<Vec<_>>();
        let addresses = |scope: &str| networks.iter().filter(|interface| interface.scope == scope).map(|interface| interface.ip_address).unique().collect();
        let data = droplet.volume_ids.iter().map(|volume| MachineDisk { id: Some(volume.to_string()), interface: None, retention: DiskRetention::Retain, boot: false });
        let observed = Machine {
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
        Self { name: Some(droplet.name), location: Location { region: Some(droplet.region.slug), zone: None }, ..Self::new(id.clone(), id, owner, power.is_settled(), observed) }
    }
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
struct Networks {
    #[serde(default)]
    v4: Vec<Interface>,
    #[serde(default)]
    v6: Vec<Interface>,
}

#[derive(Deserialize)]
struct Interface {
    #[serde(rename = "type")]
    scope: String,
    ip_address: IpAddr,
}

#[derive(Deserialize)]
pub(crate) struct Links {
    #[serde(default)]
    actions: Vec<Link>,
}

impl Links {
    pub(crate) fn action(&self, kind: &str) -> Option<Operation> { self.actions.iter().find(|link| link.rel == kind).map(|link| link.id.into()) }
}

#[derive(Deserialize)]
struct Link {
    id: NonZero<u64>,
    rel: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Machine> for Team {
    fn list(&self) -> Discovery<'_, Machine> {
        let (droplets, accelerated) = (self.client.rows::<Droplet>(["droplets"], []), self.client.rows::<Droplet>(["droplets"], [("type", "gpus")]));
        droplets.chain(accelerated).map_ok(Observation::from).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Machine>>, ProviderError> {
        match lookup {
            Lookup::Id(id) => Ok(self.client.find::<Single>(["droplets", numeric(id)?.to_string().as_str()]).await?.map(|answer| answer.droplet.into())),
            Lookup::Owner(_) => lookup.select(PROVIDER, Supplier::<Machine>::list(self)).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        (request.boot.bytes.is_none() && request.boot.kind.is_none()).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the Droplet size fixes its boot disk")))?;
        let vpc = request.joins(PROVIDER, launch.vpc.as_deref(), |network| &network.network)?;
        let subnet = request.joins(PROVIDER, launch.subnet.as_deref(), |network| &network.subnet)?;
        (subnet.is_none() || vpc.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "a subnet needs its VPC"))?;
        let mut body = json!({
            "name": request.name,
            "region": self.region()?,
            "size": request.size.name(PROVIDER)?,
            "image": launch.image.parse::<u64>().map_or_else(|_| json!(launch.image), |id| json!(id)),
            "tags": iter::once(owner_tag(owner)).chain(vpc.map(network_tag)).collect::<Vec<_>>(),
            "ipv6": launch.ipv6,
            "user_data": user_data("root", request.public_key)
        });
        if let Some(fields) = body.as_object_mut() {
            fields.extend([("vpc_uuid", vpc), ("subnet_uuid", subnet)].into_iter().filter_map(|(field, id)| Some((field.to_owned(), id?.into()))));
        }
        let Single { droplet, links } = self.client.write(Method::POST, ["droplets"], &body).await?;
        Ok(Submission::new(droplet.id.to_string(), links.and_then(|links| links.action("create"))))
    }

    async fn mark(&self, found: &Observation<Machine>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, "droplet", &found.identity.id, owner).await }

    async fn apply(&self, found: &Observation<Machine>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let body = match change {
            Change::Power(Power::On) => json!({ "type": "power_on" }),
            Change::Power(Power::Off) => json!({ "type": "shutdown" }),
            Change::Power(Power::Cut) => json!({ "type": "power_off" }),
            Change::Resize(size) => json!({ "type": "resize", "size": size.name(PROVIDER)?, "disk": false }),
            Change::Retain(_) => return Err(PROVIDER.refuse(id, Refusal::Unsupported("a Droplet's boot disk goes with it and its volumes stay"))),
        };
        self.client.act(["droplets", id, "actions"], &body).await.map(Some)
    }

    async fn delete(&self, found: &Observation<Machine>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["droplets", &found.identity.id]).await.map(|()| None) }
}

pub(crate) async fn mark(team: &Team, kind: &str, id: &str, owner: Uuid) -> Result<Option<Operation>, ProviderError> { team.client.tag(&owner_tag(owner), kind, [id]).await.map(|()| None) }

pub(crate) fn owner_tag(owner: Uuid) -> String { format!("{}:{owner}", Owner::KEY) }

pub(crate) fn marked(tags: &[String]) -> Option<Owner> { Owner::among(tags.iter().filter_map(|tag| tag.split_once(':'))) }

pub(crate) fn numeric(id: &str) -> Result<NonZero<u64>, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID")) }
