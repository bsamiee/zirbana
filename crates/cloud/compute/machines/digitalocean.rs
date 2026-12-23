use core::fmt::Display;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future::join;
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Action, ActionId, Client, omitted};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Change, CreateRequest, DiskRetention, Machine, MachineIdentity, NetworkAttachment, PowerState};
use crate::cloud_init::user_data;
use crate::hardware::Hardware;
use crate::resource::{Operation, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Machines {
    pub(crate) client: Client,
    pub(crate) region: Option<String>,
    pub(crate) size: String,
}

impl Machines {
    #[must_use]
    pub const fn new(client: Client, region: Option<String>, size: String) -> Self { Self { client, region, size } }

    pub(crate) fn matches_size(&self, machine: &Machine) -> bool { self.size == machine.size }

    pub(crate) async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let id = id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID"))?;
        let found = find(&self.client, id).await?.map(Droplet::describe);
        found
            .as_ref()
            .zip(self.region.as_deref())
            .is_none_or(|(machine, region)| machine.region.eq_ignore_ascii_case(region))
            .then_some(found)
            .ok_or_else(|| ProviderError::configuration(PROVIDER, id, "the Droplet is in another region"))
    }

    pub(crate) async fn create(&self, launch: &Launch, request: &CreateRequest<'_>, public_key: &str) -> Result<Creation, ProviderError> {
        #[derive(Serialize)]
        struct Create<'reply> {
            name: &'reply str,
            region: &'reply str,
            size: &'reply str,
            image: Image<'reply>,
            tags: [&'reply str; 1],
            ipv6: bool,
            user_data: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            vpc_uuid: Option<Uuid>,
            #[serde(skip_serializing_if = "Option::is_none")]
            subnet_uuid: Option<Uuid>,
        }

        #[derive(Serialize)]
        #[serde(untagged)]
        enum Image<'reply> {
            Id(NonZero<u64>),
            Slug(&'reply str),
        }

        let operation = "create a Droplet";
        let name = request.name;
        let owner = &owner_tag(request.owner);
        let region = self.region.as_deref().filter(|region| !region.is_empty()).ok_or_else(|| ProviderError::configuration(PROVIDER, name, "a Droplet needs a region"))?;
        let (vpc, subnet) = match request.network {
            Some(NetworkAttachment { network, subnet, .. })
                if launch.vpc.as_deref().is_none_or(|id| id.eq_ignore_ascii_case(network)) && launch.subnet.as_deref().is_none_or(|id| id.eq_ignore_ascii_case(subnet)) =>
                (Some(network.as_str()), Some(subnet.as_str())),
            Some(_) => return Err(ProviderError::configuration(PROVIDER, name, "the declared and prepared network IDs differ")),
            None => (launch.vpc.as_deref(), launch.subnet.as_deref()),
        };
        let vpc = vpc.map(str::parse::<Uuid>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the Droplet VPC UUID"))?;
        let subnet = subnet.map(str::parse::<Uuid>).transpose().map_err(ProviderError::sdk(PROVIDER, "read the Droplet subnet UUID"))?;
        (subnet.is_none() || vpc.is_some()).ok_or_else(|| ProviderError::sdk(PROVIDER, operation)("a subnet requires its VPC ID"))?;
        let body = Create {
            name,
            region,
            size: &self.size,
            image: launch.image.parse().map_or(Image::Slug(&launch.image), Image::Id),
            tags: [owner],
            ipv6: launch.ipv6,
            user_data: user_data("root", public_key),
            vpc_uuid: vpc,
            subnet_uuid: subnet,
        };
        let Single { droplet, links } = self.client.write(Method::POST, ["droplets"], &body).await?;
        owns(&droplet, owner)
            .and_then(|()| {
                droplet
                    .name
                    .eq_ignore_ascii_case(name)
                    .then_some(Creation { id: droplet.id.to_string(), action: links.and_then(|links| links.action("create")) })
                    .ok_or_else(|| ProviderError::sdk(PROVIDER, operation)(format!("the response returned unexpected Droplet {}", droplet.id)))
            })
            .map_err(ProviderError::unconfirmed)
    }

    pub(crate) async fn recover(&self, _launch: &Launch, request: &CreateRequest<'_>, held: Option<&Creation>) -> Result<Option<Creation>, ProviderError> {
        match held {
            Some(held) => Ok(Some(held.clone())),
            None => find_tagged(&self.client, request.name, &owner_tag(request.owner)).await.map(|id| id.map(|id| Creation { id, action: None })),
        }
    }

    pub(crate) async fn is_created(&self, creation: &Creation) -> Result<bool, ProviderError> {
        let Creation { id, action: Some(ActionId { id: action }) } = creation else { return Ok(true) };
        let operation = "observe the Droplet creation";
        let resource = id.parse::<NonZero<u64>>().map_err(ProviderError::sdk(PROVIDER, operation))?;
        match self.client.find::<DropletActionResponse>(["droplets", id, "actions", &action.to_string()]).await? {
            None => Ok(find(&self.client, resource).await?.is_some_and(|droplet| matches!(droplet.status.as_str(), "active" | "off"))),
            Some(found)
                if found.action.action.id == *action && found.action.resource_id.is_none_or(|actual| actual == resource.get()) && found.action.kind.as_deref().is_none_or(|kind| kind == "create") =>
                found.action.action.progress().map(|progress| progress == Progress::Finished),
            Some(_) => Err(omitted(operation, format_args!("action {action} for Droplet {id}"))),
        }
    }

    pub(crate) async fn adopt(&self, machine: MachineIdentity<'_>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (id, owner) = recorded(machine)?;
        let held = existing(&self.client, id).await?;
        if !is_tagged(&held.tags, &owner, id)? {
            assign_tag(&self.client, &owner, "droplet", id).await?;
        }
        Ok(Submitted::new(machine.id, None))
    }

    pub(crate) async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let (id, owner) = recorded(machine)?;
        find(&self.client, id).await?.map_or(Ok(false), |droplet| is_tagged(&droplet.tags, &owner, id))
    }

    pub(crate) async fn update(&self, machine: MachineIdentity<'_>, change: Change, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (id, owner) = recorded(machine)?;
        let action = match change {
            Change::Power(running) => self.power(id, running, &owner).await?,
            Change::Resize => self.resize(id, &owner).await?,
            Change::DiskRetention(disks) => {
                require_deleted_disk(machine, disks)?;
                None
            }
        };
        Ok(Submitted::new(machine.id, action.map(Operation::Digitalocean)))
    }

    async fn power(&self, id: NonZero<u64>, running: bool, owner: &str) -> Result<Option<ActionId>, ProviderError> {
        let held = existing(&self.client, id).await?;
        owns(&held, owner)?;
        match (held.status.as_str(), running) {
            ("active", true) | ("off", false) => Ok(None),
            ("off", true) | ("active", false) => {
                let action = if running { "power_on" } else { "shutdown" };
                start_action(&self.client, &["droplets", &id.to_string(), "actions"], &serde_json::json!({ "type": action })).await.map(Some)
            }
            (state, _) => Err(ProviderError::sdk(PROVIDER, "change Droplet power")(format!("Droplet {id} reported {state}"))),
        }
    }

    async fn resize(&self, id: NonZero<u64>, owner: &str) -> Result<Option<ActionId>, ProviderError> {
        let size = self.size.as_str();
        let current = existing(&self.client, id).await?;
        owns(&current, owner)?;
        match (current.size_slug.as_str(), current.status.as_str()) {
            (held, _) if held == size => Ok(None),
            (_, "off") => start_action(&self.client, &["droplets", &id.to_string(), "actions"], &serde_json::json!({ "type": "resize", "size": size, "disk": false })).await.map(Some),
            (_, state) => Err(ProviderError::sdk(PROVIDER, "resize a powered-off Droplet")(format!("Droplet {id} reported {state}"))),
        }
    }

    pub(crate) async fn delete(&self, machine: MachineIdentity<'_>, disks: DiskRetention, _request: Uuid) -> Result<Submitted, ProviderError> {
        require_deleted_disk(machine, disks)?;
        let (id, owner) = recorded(machine)?;
        if let Some(held) = find(&self.client, id).await? {
            owns(&held, &owner)?;
            self.client.delete(["droplets", machine.id]).await?;
        }
        Ok(Submitted::new(machine.id, None))
    }

    pub(crate) async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let (id, owner) = recorded(machine)?;
        find(&self.client, id).await?.map_or(Ok(true), |found| owns(&found, &owner).map(|()| false))
    }

    pub(crate) async fn status(&self, action: &ActionId) -> Result<Progress, ProviderError> { self.client.action(*action).await }
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub vpc: Option<String>,
    pub subnet: Option<String>,
    pub ipv6: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creation {
    pub id: String,
    pub action: Option<ActionId>,
}

#[derive(Deserialize)]
pub(crate) struct Droplet {
    id: NonZero<u64>,
    name: String,
    status: String,
    region: Region,
    size_slug: String,
    size: Option<Size>,
    vcpus: Option<u32>,
    memory: Option<u64>,
    networks: Networks,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct Size {
    gpu_info: Option<Gpus>,
}

#[derive(Deserialize)]
struct Region {
    slug: String,
}

#[derive(Deserialize)]
struct Gpus {
    count: Option<u32>,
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
    scope: Option<Scope>,
    ip_address: Option<IpAddr>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Public,
    Private,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct Single {
    droplet: Droplet,
    links: Option<Links>,
}

#[derive(Deserialize)]
struct Multiple {
    droplets: Vec<Droplet>,
}

#[derive(Deserialize)]
pub(crate) struct Links {
    #[serde(default)]
    actions: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    id: Option<NonZero<u64>>,
    rel: Option<String>,
}

#[derive(Deserialize)]
struct DropletAction {
    #[serde(flatten)]
    action: Action,
    resource_id: Option<u64>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct DropletActionResponse {
    action: DropletAction,
}

impl Links {
    pub(crate) fn action(&self, kind: &str) -> Option<ActionId> {
        self.actions.iter().filter(|link| link.rel.as_deref() == Some(kind)).filter_map(|link| link.id).unique().exactly_one().ok().map(|id| ActionId { id })
    }
}

impl Droplet {
    fn describe(self) -> Machine {
        let public = |scope: &Option<Scope>| matches!(scope, Some(Scope::Public));
        let private = |scope: &Option<Scope>| matches!(scope, Some(Scope::Private));
        let interfaces = self.networks.v4.iter().chain(&self.networks.v6);
        let addresses = |matches: fn(&Option<Scope>) -> bool| interfaces.clone().filter(|interface| matches(&interface.scope)).filter_map(|interface| interface.ip_address).unique().collect();
        let power = match self.status.as_str() {
            "active" => PowerState::Running,
            "off" => PowerState::Stopped,
            "new" => PowerState::Transitioning,
            _ => PowerState::Unknown,
        };
        Machine {
            id: self.id.to_string(),
            state: self.status,
            power,
            region: self.region.slug,
            zone: None,
            size: self.size_slug,
            hardware: Hardware {
                vcpus: self.vcpus.filter(|&cpus| cpus > 0),
                memory_bytes: self.memory.and_then(|memory| memory.checked_mul(MIB)),
                gpus: self.size.and_then(|size| size.gpu_info.map_or(Some(0), |gpus| gpus.count)),
                ..Hardware::default()
            },
            public: addresses(public),
            private: addresses(private),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DROPLETS]

pub(crate) async fn find(client: &Client, id: NonZero<u64>) -> Result<Option<Droplet>, ProviderError> {
    client
        .find::<Single>(["droplets", &id.to_string()])
        .await?
        .map(|found| (found.droplet.id == id).then_some(found.droplet).ok_or_else(|| omitted("observe a Droplet", format_args!("Droplet {id}"))))
        .transpose()
}

async fn find_tagged(client: &Client, name: &str, ownership: &str) -> Result<Option<String>, ProviderError> {
    let operation = "find a Droplet by its owner tag";
    let (tagged_cpu, accelerators) =
        join(client.list(["droplets"], [("tag_name", ownership)], |page: Multiple| page.droplets), client.list(["droplets"], [("type", "gpus")], |page: Multiple| page.droplets)).await;
    let tagged_cpu = tagged_cpu?;
    let gpu = accelerators?.into_iter().filter(|droplet| droplet.tags.iter().any(|tag| tag == ownership));
    let identities = tagged_cpu
        .into_iter()
        .chain(gpu)
        .map(|droplet| {
            owns(&droplet, ownership)?;
            droplet
                .name
                .eq_ignore_ascii_case(name)
                .then_some(droplet.id)
                .ok_or_else(|| ProviderError::sdk(PROVIDER, operation)(format!("tag {ownership} identifies Droplet {} named {}, expected {name}", droplet.id, droplet.name)))
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    match identities.len() {
        0 | 1 => Ok(identities.first().map(ToString::to_string)),
        _ => Err(ProviderError::sdk(PROVIDER, operation)(format!("tag {ownership} identifies multiple Droplets ({})", identities.iter().format(", ")))),
    }
}

pub(crate) async fn existing(client: &Client, id: NonZero<u64>) -> Result<Droplet, ProviderError> {
    find(client, id).await?.ok_or_else(|| ProviderError::configuration(PROVIDER, id, "the Droplet does not exist"))
}

pub(crate) async fn start_action(client: &Client, path: &[&str], body: &impl Serialize) -> Result<ActionId, ProviderError> {
    #[derive(Deserialize)]
    struct Answer {
        action: Action,
    }
    client.write::<Answer>(Method::POST, path.iter().copied(), body).await.map(|answer| ActionId { id: answer.action.id })
}

pub(crate) fn droplet_id(machine: MachineIdentity<'_>) -> Result<NonZero<u64>, ProviderError> {
    (machine.id == machine.immutable).ok_or_else(|| ProviderError::configuration(PROVIDER, machine.id, "the recorded Droplet ID differs from the target"))?;
    machine.id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Droplet ID"))
}

fn recorded(machine: MachineIdentity<'_>) -> Result<(NonZero<u64>, String), ProviderError> { Ok((droplet_id(machine)?, owner_tag(machine.owner(PROVIDER)?))) }

fn require_deleted_disk(machine: MachineIdentity<'_>, disks: DiskRetention) -> Result<(), ProviderError> {
    (disks == DiskRetention::Delete).ok_or_else(|| ProviderError::configuration(PROVIDER, machine.id, "deleting a Droplet deletes its root disk"))
}

// --- [OWNERS]

pub(crate) fn owner_tag(owner: Uuid) -> String { format!("owner:{owner}") }

pub(crate) fn tagged_owner(tags: &[String]) -> Option<Uuid> { tags.iter().filter_map(|tag| tag.strip_prefix("owner:")).unique().exactly_one().ok()?.parse().ok() }

pub(crate) fn is_tagged(tags: &[String], identity: &str, subject: impl Display) -> Result<bool, ProviderError> {
    let namespace = identity.split_once(':').map(|(prefix, _)| prefix);
    match tags.iter().find(|tag| tag.as_str() != identity && tag.split_once(':').is_some_and(|(other, _)| Some(other) == namespace)) {
        Some(other) => Err(ProviderError::sdk(PROVIDER, "match the owner tag")(format!("{subject} already belongs to {other}"))),
        None => Ok(tags.iter().any(|tag| tag == identity)),
    }
}

pub(crate) async fn assign_tag(client: &Client, ownership: &str, kind: &str, id: impl Display) -> Result<(), ProviderError> {
    let path = ["tags", ownership];
    let present = client.find::<serde::de::IgnoredAny>(path).await?.is_some();
    if present {
        Ok(())
    } else {
        match client.submit(Method::POST, ["tags"], Some(&serde_json::json!({ "name": ownership }))).await {
            Err(error) if error.status() == Some(StatusCode::CONFLICT) => Ok(()),
            result => result,
        }
    }?;
    let resource = serde_json::json!({ "resources": [{ "resource_id": id.to_string(), "resource_type": kind }] });
    client.submit(Method::POST, ["tags", ownership, "resources"], Some(&resource)).await
}

pub(crate) fn owns(droplet: &Droplet, ownership: &str) -> Result<(), ProviderError> {
    is_tagged(&droplet.tags, ownership, droplet.id)?.ok_or_else(|| ProviderError::sdk(PROVIDER, "match the Droplet owner")(format!("Droplet {} does not carry tag {ownership}", droplet.id)))
}
