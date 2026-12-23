use core::net::IpAddr;
use core::num::NonZero;

use async_trait::async_trait;
use bytesize::MIB;
use futures::future::join;
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{CreateRequest, DiskRetention, Instance, Machine, MachineDisk, MachineProvider, PowerState, Receipt};
use crate::cloud_init::user_data;
use crate::disks::Disk;
use crate::hardware::Hardware;
use crate::offers::{self, Offer};
use crate::resource::{Lookup, Observation, Scope};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REGIONS]

#[derive(Debug, Clone)]
pub struct Region {
    pub client: Client,
    pub slug: Option<String>,
}

impl Region {
    pub(crate) fn slug(&self) -> Result<&str, ProviderError> { self.slug.as_deref().ok_or_else(|| refused("a DigitalOcean resource", "creating it needs a region")) }

    pub(crate) async fn droplet(&self, lookup: Lookup<'_>) -> Result<Option<Droplet>, ProviderError> {
        #[derive(Deserialize)]
        struct Multiple {
            droplets: Vec<Droplet>,
        }

        let found = match lookup {
            Lookup::Id(id) => self.client.find::<Single>(["droplets", numeric(id)?.to_string().as_str()]).await?.map(|answer| answer.droplet),
            Lookup::Owner(owner) => {
                let tag = owner_tag(owner);
                let (tagged, accelerated) = join(
                    self.client.list(["droplets"], [("tag_name", tag.as_str())], |page: Multiple| page.droplets),
                    self.client.list(["droplets"], [("type", "gpus")], |page: Multiple| page.droplets),
                )
                .await;
                unique(tagged?.into_iter().chain(accelerated?).filter(|droplet| droplet.tags.contains(&tag)).unique_by(|droplet| droplet.id), lookup)?
            }
        };
        let is_foreign = found.as_ref().zip(self.slug.as_deref()).is_some_and(|(droplet, slug)| droplet.region.slug != slug);
        (!is_foreign).then_some(found).ok_or_else(|| refused(lookup, "the Droplet is in another region"))
    }

    pub(crate) async fn mark(&self, tag: &str, kind: &str, id: &str) -> Result<(), ProviderError> {
        match self.client.submit(Method::POST, ["tags"], Some(&json!({ "name": tag }))).await {
            Err(error) if error.status() == Some(StatusCode::CONFLICT) => Ok(()),
            result => result,
        }?;
        self.client.submit(Method::POST, ["tags", tag, "resources"], Some(&json!({ "resources": [{ "resource_id": id, "resource_type": kind }] }))).await
    }
}

#[async_trait(?Send)]
impl Scope for Region {
    fn provider(&self) -> Provider { PROVIDER }

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError> { Ok(self.droplet(lookup).await?.as_ref().map(Droplet::describe)) }

    async fn disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { self.read_disk(lookup).await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

// --- [MACHINES]

#[derive(Debug, Clone)]
pub struct Machines {
    pub region: Region,
    pub size: String,
    pub launch: Option<Launch>,
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub vpc: Option<String>,
    pub subnet: Option<String>,
    pub ipv6: bool,
}

#[async_trait(?Send)]
impl MachineProvider for Machines {
    fn scope(&self) -> &dyn Scope { &self.region }

    fn matches_size(&self, size: &str, _: &Hardware) -> bool { self.size == size }

    async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> { self.region.droplet(Lookup::Id(id)).await.map(|found| found.map(Machine::from)) }

    async fn offer(&self, _: Timestamp) -> Result<Offer, ProviderError> { offers::digitalocean::read(self).await }

    async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError> {
        let launch = self.launch.as_ref().ok_or_else(|| refused(request.name, "creating a Droplet needs its launch settings"))?;
        let selected = |declared: &Option<String>, prepared: Option<&String>| match (declared, prepared) {
            (Some(declared), Some(prepared)) if !declared.eq_ignore_ascii_case(prepared) => Err(refused(declared, "the declared network differs from the prepared one")),
            (declared, prepared) => Ok(prepared.or(declared.as_ref()).cloned()),
        };
        let vpc = selected(&launch.vpc, request.network.map(|network| &network.network))?;
        let subnet = selected(&launch.subnet, request.network.map(|network| &network.subnet))?;
        (subnet.is_none() || vpc.is_some()).ok_or_else(|| refused(request.name, "a subnet needs its VPC"))?;
        let mut body = json!({
            "name": request.name,
            "region": self.region.slug()?,
            "size": self.size,
            "image": launch.image.parse::<u64>().map_or_else(|_| json!(launch.image), |id| json!(id)),
            "tags": [owner_tag(request.owner)],
            "ipv6": launch.ipv6,
            "user_data": user_data("root", request.public_key)
        });
        if let Some(fields) = body.as_object_mut() {
            fields.extend([("vpc_uuid", vpc), ("subnet_uuid", subnet)].into_iter().filter_map(|(field, id)| Some((field.to_owned(), id?.into()))));
        }
        let Single { droplet, links } = self.region.client.write(Method::POST, ["droplets"], &body).await?;
        let id = droplet.id.to_string();
        Ok(Receipt::new(id.clone(), Some(id), request.owner, links.and_then(|links| links.action("create"))))
    }

    async fn adopt(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.region.mark(&owner_tag(owner), "droplet", &machine.identity.id).await.map(|()| None)
    }

    async fn set_power(&self, machine: &Observation<Instance>, running: bool, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let action = if running { "power_on" } else { "shutdown" };
        self.region.client.act(["droplets", &machine.identity.id, "actions"], &json!({ "type": action })).await.map(Some)
    }

    async fn resize(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.region.client.act(["droplets", &machine.identity.id, "actions"], &json!({ "type": "resize", "size": self.size, "disk": false })).await.map(Some)
    }

    async fn delete(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.region.client.delete(["droplets", &machine.identity.id]).await.map(|()| None) }
}

// --- [ANSWERS]

#[derive(Deserialize)]
struct Single {
    droplet: Droplet,
    links: Option<Links>,
}

#[serde_as]
#[derive(Deserialize)]
pub(crate) struct Droplet {
    id: NonZero<u64>,
    status: String,
    region: RegionSlug,
    size_slug: String,
    size: Option<Size>,
    vcpus: Option<u32>,
    memory: Option<u64>,
    networks: Networks,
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

    fn describe(&self) -> Observation<Instance> {
        let id = self.id.to_string();
        let power = self.power();
        let boot = MachineDisk { id: None, interface: None, retention: DiskRetention::Delete, boot: true };
        let observed = Instance { size: self.size_slug.clone(), hardware: Hardware::default(), power, disks: vec![boot], interfaces: Vec::new() };
        Observation::new(id.clone(), id, tagged_owner(&self.tags, "owner:"), matches!(power, PowerState::Running | PowerState::Stopped), observed)
    }
}

impl From<Droplet> for Machine {
    fn from(droplet: Droplet) -> Self {
        let power = droplet.power();
        let interfaces = droplet.networks.v4.into_iter().chain(droplet.networks.v6).collect::<Vec<_>>();
        let addresses = |scope: &str| interfaces.iter().filter(|interface| interface.scope == scope).map(|interface| interface.ip_address).unique().collect();
        Self {
            id: droplet.id.to_string(),
            state: droplet.status,
            power,
            region: droplet.region.slug,
            zone: None,
            size: droplet.size_slug,
            hardware: Hardware {
                vcpus: droplet.vcpus.filter(|&cpus| cpus > 0),
                memory_bytes: droplet.memory.and_then(|memory| memory.checked_mul(MIB)),
                gpus: droplet.size.and_then(|size| size.gpu_info.map_or(Some(0), |gpus| gpus.count)),
                ..Hardware::default()
            },
            public: addresses("public"),
            private: addresses("private"),
        }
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

pub(crate) fn owner_tag(owner: Uuid) -> String { format!("owner:{owner}") }

pub(crate) fn tagged_owner(tags: &[String], namespace: &str) -> Option<Uuid> { tags.iter().find_map(|tag| tag.strip_prefix(namespace)?.parse().ok()) }

pub(crate) fn unique<T>(found: impl IntoIterator<Item = T>, resource: impl core::fmt::Display) -> Result<Option<T>, ProviderError> {
    found.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, resource))
}

pub(crate) fn refused(resource: impl core::fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }

fn numeric(id: &str) -> Result<NonZero<u64>, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID")) }
