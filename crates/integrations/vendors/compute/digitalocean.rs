use core::fmt::Display;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future::join;
use itertools::Itertools;
use oci_spec::image::Arch;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::local::UserName;

use super::{DropletLaunch, Instance, PowerState, cloud_init};
use crate::account::Provider;
use crate::capacity::Hardware;
use crate::digitalocean::{Api, missing};
use crate::errors::{VendorsError, sdk};

const PROVIDER: Provider = Provider::Digitalocean;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct DropletCreate<'input> {
    pub name: &'input str,
    pub ownership: &'input str,
    pub region: &'input str,
    pub size: &'input str,
    pub image: &'input str,
    pub ssh_key: &'input str,
    pub vpc: Option<Uuid>,
    pub subnet: Option<Uuid>,
    pub ipv6: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalOceanAction {
    pub id: NonZero<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActionState {
    Pending,
    Complete,
    Expired,
    Failed,
}

#[derive(Deserialize)]
pub(super) struct Droplet {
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
pub(super) struct Links {
    #[serde(default)]
    actions: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    id: Option<NonZero<u64>>,
    rel: Option<String>,
}

#[derive(Deserialize)]
struct Action {
    id: NonZero<u64>,
    status: String,
}

#[derive(Deserialize)]
struct DropletAction {
    #[serde(flatten)]
    action: Action,
    resource_id: Option<u64>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl Links {
    pub(super) fn action(&self, kind: &str) -> Option<DigitalOceanAction> {
        self.actions.iter().filter(|link| link.rel.as_deref() == Some(kind)).filter_map(|link| link.id).unique().exactly_one().ok().map(|id| DigitalOceanAction { id })
    }
}

impl Action {
    fn state(&self) -> Result<ActionState, VendorsError> {
        match self.status.as_str() {
            "in-progress" => Ok(ActionState::Pending),
            "completed" => Ok(ActionState::Complete),
            "errored" => Ok(ActionState::Failed),
            state => Err(sdk(PROVIDER, "read action status")(format!("action {} reported {state}", self.id))),
        }
    }
}

#[derive(Deserialize)]
struct ActionResponse {
    action: Action,
}

#[derive(Deserialize)]
struct DropletActionResponse {
    action: DropletAction,
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observe(id: &str, api: &Api) -> Result<Instance, VendorsError> {
    let id = id.parse().map_err(sdk(PROVIDER, "decode the Droplet ID"))?;
    read(api, id).await?.map(Droplet::instance).ok_or_else(|| VendorsError::MissingInstance { provider: PROVIDER, id: id.to_string() })
}

pub(super) async fn read(api: &Api, id: NonZero<u64>) -> Result<Option<Droplet>, VendorsError> {
    api.find::<Single>(["droplets", &id.to_string()])
        .await?
        .map(|found| (found.droplet.id == id).then_some(found.droplet).ok_or_else(|| missing("observe a Droplet", format_args!("Droplet {id}"))))
        .transpose()
}

impl Droplet {
    fn instance(self) -> Instance {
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
        Instance {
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
                architectures: vec![Arch::Amd64],
                ..Hardware::default()
            },
            public: addresses(public),
            private: addresses(private),
        }
    }
}

pub(super) async fn lookup(name: &str, ownership: &str, api: &Api) -> Result<Option<String>, VendorsError> {
    let operation = "find a Droplet by its allocation tag";
    let (tagged_cpu, accelerators) =
        join(api.list(["droplets"], [("tag_name", ownership)], |page: Multiple| page.droplets), api.list(["droplets"], [("type", "gpus")], |page: Multiple| page.droplets)).await;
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
                .ok_or_else(|| sdk(PROVIDER, operation)(format!("tag {ownership} identifies Droplet {} named {}, expected {name}", droplet.id, droplet.name)))
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    match identities.len() {
        0 | 1 => Ok(identities.first().map(ToString::to_string)),
        _ => Err(sdk(PROVIDER, operation)(format!("tag {ownership} identifies multiple Droplets ({})", identities.iter().format(", ")))),
    }
}

// --- [LIFECYCLE] -----------------------------------------------------------------------

pub(super) async fn create(input: &DropletCreate<'_>, api: &Api) -> Result<DropletLaunch, VendorsError> {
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

    let DropletCreate { name, ownership, region, size, image, ssh_key, vpc, subnet, ipv6 } = *input;
    let operation = "create a Droplet";
    (subnet.is_none() || vpc.is_some()).then_some(()).ok_or_else(|| sdk(PROVIDER, operation)("a subnet requires its VPC ID"))?;
    let body = Create {
        name,
        region,
        size,
        image: image.parse().map_or(Image::Slug(image), Image::Id),
        tags: [ownership],
        ipv6,
        user_data: cloud_init(&UserName::default(), ssh_key),
        vpc_uuid: vpc,
        subnet_uuid: subnet,
    };
    let Single { droplet, links } = api.write(Method::POST, ["droplets"], &body).await?;
    owns(&droplet, ownership)
        .and_then(|()| {
            droplet
                .name
                .eq_ignore_ascii_case(name)
                .then_some(DropletLaunch { id: droplet.id.to_string(), action: links.and_then(|links| links.action("create")).map(|action| action.id) })
                .ok_or_else(|| sdk(PROVIDER, operation)(format!("the response returned unexpected allocation {}", droplet.id)))
        })
        .map_err(VendorsError::unconfirmed)
}

pub(super) async fn adopted(id: NonZero<u64>, ownership: &str, api: &Api) -> Result<bool, VendorsError> { read(api, id).await?.map_or(Ok(false), |droplet| tagged(&droplet.tags, ownership, id)) }

pub(super) async fn adopt(id: NonZero<u64>, ownership: &str, api: &Api) -> Result<(), VendorsError> {
    let held = existing(api, id).await?;
    if tagged(&held.tags, ownership, id)? { Ok(()) } else { assign_tag(api, ownership, "droplet", id).await }
}

pub(super) async fn assign_tag(api: &Api, ownership: &str, kind: &str, id: impl Display) -> Result<(), VendorsError> {
    let path = ["tags", ownership];
    let present = api.find::<serde::de::IgnoredAny>(path).await?.is_some();
    if present {
        Ok(())
    } else {
        match api.submit(Method::POST, ["tags"], Some(&serde_json::json!({ "name": ownership }))).await {
            Err(error) if error.status() == Some(StatusCode::CONFLICT) => Ok(()),
            result => result,
        }
    }?;
    let resource = serde_json::json!({ "resources": [{ "resource_id": id.to_string(), "resource_type": kind }] });
    api.submit(Method::POST, ["tags", ownership, "resources"], Some(&resource)).await
}

pub(super) async fn action_request(api: &Api, path: &[&str], body: &impl Serialize) -> Result<DigitalOceanAction, VendorsError> {
    api.write::<ActionResponse>(Method::POST, path.iter().copied(), body).await.map(|response| DigitalOceanAction { id: response.action.id })
}

pub(super) async fn execute(api: &Api, id: NonZero<u64>, ownership: &str, body: &impl Serialize) -> Result<DigitalOceanAction, VendorsError> {
    owns(&existing(api, id).await?, ownership)?;
    action_request(api, &["droplets", &id.to_string(), "actions"], body).await
}

pub(super) async fn resize(id: NonZero<u64>, size: &str, disk: bool, ownership: &str, api: &Api) -> Result<Option<DigitalOceanAction>, VendorsError> {
    let current = existing(api, id).await?;
    owns(&current, ownership)?;
    match (current.size_slug.as_str(), current.status.as_str()) {
        (held, _) if held == size => Ok(None),
        (_, "off") => action_request(api, &["droplets", &id.to_string(), "actions"], &serde_json::json!({ "type": "resize", "size": size, "disk": disk })).await.map(Some),
        (_, state) => Err(sdk(PROVIDER, "resize a powered-off Droplet")(format!("Droplet {id} reported {state}"))),
    }
}

pub(super) async fn power(id: NonZero<u64>, running: bool, ownership: &str, api: &Api) -> Result<Option<DigitalOceanAction>, VendorsError> {
    let held = existing(api, id).await?;
    owns(&held, ownership)?;
    match (held.status.as_str(), running) {
        ("active", true) | ("off", false) => Ok(None),
        ("off", true) | ("active", false) => {
            let action = if running { "power_on" } else { "shutdown" };
            action_request(api, &["droplets", &id.to_string(), "actions"], &serde_json::json!({ "type": action })).await.map(Some)
        }
        (state, _) => Err(sdk(PROVIDER, "change Droplet power")(format!("Droplet {id} reported {state}"))),
    }
}

pub(super) async fn remove(id: NonZero<u64>, ownership: &str, api: &Api) -> Result<(), VendorsError> {
    match read(api, id).await? {
        None => Ok(()),
        Some(held) => {
            owns(&held, ownership)?;
            api.remove(["droplets", &id.to_string()]).await
        }
    }
}

pub(super) async fn action(receipt: DigitalOceanAction, api: &Api) -> Result<ActionState, VendorsError> {
    let id = receipt.id;
    match api.find::<ActionResponse>(["actions", &id.to_string()]).await? {
        None => Ok(ActionState::Expired),
        Some(found) if found.action.id == id => found.action.state(),
        Some(_) => Err(missing("observe the action", format_args!("action {id}"))),
    }
}

pub(super) async fn launch(id: &str, action: NonZero<u64>, api: &Api) -> Result<bool, VendorsError> {
    let operation = "observe the Droplet creation";
    let resource = id.parse::<NonZero<u64>>().map_err(sdk(PROVIDER, operation))?;
    match api.find::<DropletActionResponse>(["droplets", id, "actions", &action.to_string()]).await? {
        None => Ok(read(api, resource).await?.is_some_and(|droplet| matches!(droplet.status.as_str(), "active" | "off"))),
        Some(found)
            if found.action.action.id == action && found.action.resource_id.is_none_or(|actual| actual == resource.get()) && found.action.kind.as_deref().is_none_or(|kind| kind == "create") =>
            match found.action.action.state()? {
                ActionState::Complete => Ok(true),
                ActionState::Pending | ActionState::Expired => Ok(false),
                ActionState::Failed => Err(sdk(PROVIDER, operation)(format!("Droplet {id} creation failed in action {action}"))),
            },
        Some(_) => Err(missing(operation, format_args!("action {action} for Droplet {id}"))),
    }
}

async fn existing(api: &Api, id: NonZero<u64>) -> Result<Droplet, VendorsError> { read(api, id).await?.ok_or_else(|| VendorsError::MissingInstance { provider: PROVIDER, id: id.to_string() }) }

pub(super) fn tagged(tags: &[String], identity: &str, subject: impl Display) -> Result<bool, VendorsError> {
    let namespace = identity.split_once(':').map(|(prefix, _)| prefix);
    match tags.iter().find(|tag| tag.as_str() != identity && tag.split_once(':').is_some_and(|(other, _)| Some(other) == namespace)) {
        Some(other) => Err(sdk(PROVIDER, "match the allocation tag")(format!("{subject} already belongs to {other}"))),
        None => Ok(tags.iter().any(|tag| tag == identity)),
    }
}

pub(super) fn owns(droplet: &Droplet, ownership: &str) -> Result<(), VendorsError> {
    tagged(&droplet.tags, ownership, droplet.id)?.then_some(()).ok_or_else(|| sdk(PROVIDER, "match the Droplet owner")(format!("Droplet {} does not carry tag {ownership}", droplet.id)))
}

pub(super) mod storage;
