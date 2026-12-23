use core::net::IpAddr;
use core::num::NonZero;
use std::sync::Arc;

use bytesize::MIB;
use itertools::Itertools;
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::hostinger::Client;
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Change, CreateRequest, DiskRetention, Machine, MachineIdentity, PowerState};
use crate::hardware::Hardware;
use crate::offers;
use crate::resource::{Operation, Submitted};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Hostinger;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Machines {
    pub(crate) client: Client,
    pub(crate) plan: String,
    pub(crate) data_center: Option<NonZero<u64>>,
    plans: Arc<OnceCell<Vec<offers::hostinger::Plan>>>,
}

impl Machines {
    #[must_use]
    pub fn new(client: Client, plan: String, data_center: Option<NonZero<u64>>) -> Self { Self { client, plan, data_center, plans: Arc::default() } }

    pub(crate) fn matches_size(&self, machine: &Machine) -> bool { self.plan == machine.size }

    pub(crate) async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let id = id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the VPS ID"))?;
        let Some(server) = self.server(id).await? else { return Ok(None) };
        let region = server.data_center_id.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the VPS location")(format!("VPS {id} did not report its data center")))?;
        match self.data_center {
            Some(expected) if expected != region => Err(ProviderError::sdk(PROVIDER, "match the VPS data center")(format!("VPS {id} is in {region}, expected {expected}"))),
            _ => Ok(()),
        }?;
        let plan = server.plan.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the VPS plan")(format!("VPS {id} did not report its plan")))?;
        let size = self.plan_name(&plan).await?;
        let public = server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect();
        let state = server.state.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the VPS state")(format!("VPS {id} did not report its state")))?;
        let power = match state.as_str() {
            "running" => PowerState::Running,
            "stopped" => PowerState::Stopped,
            "suspended" => PowerState::Suspended,
            "initial" | "creating" | "starting" | "stopping" | "recreating" | "restoring" | "suspending" | "unsuspending" | "destroying" | "stopping_recovery" => PowerState::Transitioning,
            _ => PowerState::Unknown,
        };
        Ok(Some(Machine {
            id: id.to_string(),
            state,
            power,
            region: region.to_string(),
            zone: None,
            size,
            hardware: Hardware {
                vcpus: server.cpus.filter(|&cpus| cpus > 0),
                memory_bytes: server.memory.filter(|&memory| memory > 0).and_then(|memory| memory.checked_mul(MIB)),
                ..Hardware::default()
            },
            public,
            private: Vec::new(),
        }))
    }

    pub async fn list(&self) -> Result<Vec<VirtualMachine>, ProviderError> { self.client.get(["vps", "v1", "virtual-machines"], &[]).await }

    pub(crate) async fn create(&self, launch: &Launch, request: &CreateRequest<'_>, public_key: &str) -> Result<Creation, ProviderError> {
        let (hostname, ssh_keys) = (host_name(request.owner), [public_key]);
        let setup = self.setup(launch, &hostname, &ssh_keys)?;
        offers::hostinger::price(&self.client, &self.plan, &launch.price).await?;
        self.order(launch, request, setup).await
    }

    async fn order(&self, launch: &Launch, request: &CreateRequest<'_>, setup: Setup<'_>) -> Result<Creation, ProviderError> {
        #[derive(Serialize)]
        struct Purchase<'input> {
            item_id: &'input str,
            #[serde(skip_serializing_if = "Option::is_none")]
            payment_method_id: Option<NonZero<u64>>,
            setup: Setup<'input>,
        }

        #[derive(Deserialize)]
        struct PurchasedServer {
            id: Option<NonZero<u64>>,
        }

        #[derive(Deserialize)]
        struct Purchased {
            order: Option<Order>,
            virtual_machine: Option<PurchasedServer>,
        }

        let request_body = Purchase { item_id: &launch.price, payment_method_id: launch.payment_method, setup };
        let (status, outcome) = self.client.write::<Purchased>(self.client.request(Method::POST, ["vps", "v1", "virtual-machines"])?.json(&request_body)).await?;
        let server = outcome.virtual_machine.and_then(|machine| machine.id);
        match (outcome.order, server) {
            (None, None) => Err(ProviderError::sdk(PROVIDER, "read the VPS order")("the provider omitted both the order and the VPS ID").unconfirmed()),
            (order, server) => {
                let pending_payment = status == StatusCode::ACCEPTED || server.is_none();
                Ok(Creation { order, machine: server, pending_payment, owner: request.owner, setup_started: !pending_payment })
            }
        }
    }

    pub(crate) async fn recover(&self, _launch: &Launch, request: &CreateRequest<'_>, held: Option<&Creation>) -> Result<Option<Creation>, ProviderError> {
        let owner = request.owner;
        let known = held.and_then(|receipt| receipt.order.as_ref()?.subscription_id.as_deref());
        let selected = self.ordered_machine(owner, held, known).await?;
        match (held, selected) {
            (None, None) => Ok(None),
            (Some(prior), None) => Ok(Some(prior.clone())),
            (prior, Some(server)) => {
                let started = is_owned(&server, owner);
                let ready = is_configured(&server, owner);
                Ok(Some(Creation {
                    order: prior.and_then(|receipt| receipt.order.clone()),
                    machine: Some(server.id),
                    pending_payment: prior.is_some_and(|receipt| receipt.pending_payment && !ready),
                    owner,
                    setup_started: prior.is_some_and(|receipt| receipt.setup_started) || started,
                }))
            }
        }
    }

    pub async fn finish_setup(&self, request: &CreateRequest<'_>, public_key: &str, prior: &Creation) -> Result<Option<Creation>, ProviderError> {
        let owner = request.owner;
        (prior.owner == owner).ok_or_else(|| ProviderError::configuration(PROVIDER, request.name, "the order belongs to another machine"))?;
        let subscription = prior.order.as_ref().and_then(|order| order.subscription_id.as_deref());
        let Some(server) = self.ordered_machine(owner, Some(prior), subscription).await? else { return Ok(None) };
        if is_owned(&server, owner) {
            return Ok(Some(Creation { machine: Some(server.id), pending_payment: prior.pending_payment && !is_configured(&server, owner), owner, setup_started: true, ..prior.clone() }));
        }
        let discovered = || (prior.machine != Some(server.id)).then(|| Creation { machine: Some(server.id), owner, ..prior.clone() });
        let Some(subscription) = subscription else { return Ok(discovered()) };
        if prior.setup_started || server.state.as_deref() != Some("initial") || server.subscription_id.as_deref() != Some(subscription) {
            return Ok(discovered());
        }
        let paid = self.client.get::<Vec<Subscription>>(["billing", "v1", "subscriptions"], &[]).await?;
        if !paid.iter().any(|held| held.id == subscription && held.status.as_deref().is_some_and(|state| state.eq_ignore_ascii_case("active"))) {
            return Ok(discovered());
        }
        let ready = match self.set_up(server.id, &self.setup(request.launch.try_into()?, &host_name(owner), &[public_key])?).await {
            Ok(server) => server,
            Err(error) if !error.rejected() => match self.server(server.id).await {
                Ok(Some(current)) if is_owned(&current, owner) => current,
                _ => return Err(error),
            },
            Err(error) => return Err(error),
        };
        Ok(Some(Creation { machine: Some(server.id), pending_payment: prior.pending_payment && !is_configured(&ready, owner), owner, setup_started: true, ..prior.clone() }))
    }

    #[expect(clippy::unused_async, reason = "every provider answers the same call")]
    pub(crate) async fn is_created(&self, creation: &Creation) -> Result<bool, ProviderError> { Ok(creation.machine.is_some() && !creation.pending_payment) }

    #[expect(clippy::unused_async, reason = "every provider answers the same call")]
    pub(crate) async fn adopt(&self, machine: MachineIdentity<'_>, _request: Uuid) -> Result<Submitted, ProviderError> {
        Err(ProviderError::configuration(PROVIDER, machine.id, "a VPS cannot carry an owner"))
    }

    #[expect(clippy::unused_async, reason = "every provider answers the same call")]
    pub(crate) async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> { Err(ProviderError::configuration(PROVIDER, machine.id, "a VPS cannot carry an owner")) }

    pub(crate) async fn update(&self, machine: MachineIdentity<'_>, change: Change, _request: Uuid) -> Result<Submitted, ProviderError> {
        match change {
            Change::Power(running) => {
                (machine.id == machine.immutable).ok_or_else(|| ProviderError::configuration(PROVIDER, machine.id, "the recorded VPS ID differs from the target"))?;
                let id = machine.id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the VPS ID"))?;
                let action = self.run(id, if running { Command::Start } else { Command::Stop }).await?;
                Ok(Submitted::new(machine.id, Some(Operation::Hostinger(ActionId { machine: id, action: action.id }))))
            }
            Change::Resize => Err(ProviderError::configuration(PROVIDER, machine.id, "an upgrade is an order for a catalog price")),
            Change::DiskRetention(_) => Err(ProviderError::configuration(PROVIDER, machine.id, "a VPS keeps its disk until its subscription ends")),
        }
    }

    #[expect(clippy::unused_async, reason = "every provider answers the same call")]
    pub(crate) async fn delete(&self, machine: MachineIdentity<'_>, _disks: DiskRetention, _request: Uuid) -> Result<Submitted, ProviderError> {
        Err(ProviderError::configuration(PROVIDER, machine.id, "a VPS ends with its subscription"))
    }

    #[expect(clippy::unused_async, reason = "every provider answers the same call")]
    pub(crate) async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> { Err(ProviderError::configuration(PROVIDER, machine.id, "a VPS ends with its subscription")) }

    pub(crate) async fn status(&self, operation: &ActionId) -> Result<Progress, ProviderError> {
        let ActionId { machine, action } = operation;
        let failed = ProviderError::sdk(PROVIDER, "complete the VPS action");
        let found = self.client.find::<Action>(["vps", "v1", "virtual-machines", &machine.to_string(), "actions", &action.to_string()]).await?;
        match found.as_ref().map(|found| (found.id == *action, found.state.as_deref())) {
            None => Ok(Progress::Expired),
            Some((false, _)) => Err(failed(format!("another action answered for {action} of VPS {machine}"))),
            Some((true, Some("success"))) => Ok(Progress::Finished),
            Some((true, Some("error"))) => Err(failed(format!("VPS {machine} action {action} failed"))),
            Some((true, Some(_))) => Ok(Progress::Pending),
            Some((true, None)) => Err(failed(format!("VPS {machine} action {action} omitted its state"))),
        }
    }

    pub async fn run(&self, id: NonZero<u64>, command: Command) -> Result<Action, ProviderError> {
        let request = match command {
            Command::Start => self.vm(Method::POST, id, &["start"]),
            Command::Stop => self.vm(Method::POST, id, &["stop"]),
            Command::Restart => self.vm(Method::POST, id, &["restart"]),
            Command::CreateSnapshot => self.vm(Method::POST, id, &["snapshot"]),
            Command::RestoreSnapshot => self.vm(Method::POST, id, &["snapshot", "restore"]),
            Command::DeleteSnapshot => self.vm(Method::DELETE, id, &["snapshot"]),
        };
        self.client.write(request?).await.map(|(_, action)| action)
    }

    pub async fn rebuild(&self, id: NonZero<u64>, rebuild: &Rebuild<'_>) -> Result<Action, ProviderError> {
        self.client.write(self.vm(Method::POST, id, &["recreate"])?.json(rebuild)).await.map(|(_, action)| action)
    }

    pub async fn ongoing_action(&self, id: NonZero<u64>) -> Result<OngoingAction, ProviderError> { self.client.get(["vps", "v1", "virtual-machines", &id.to_string(), "ongoing-action"], &[]).await }

    pub async fn snapshot(&self, id: NonZero<u64>) -> Result<Option<Snapshot>, ProviderError> { self.client.find(["vps", "v1", "virtual-machines", &id.to_string(), "snapshot"]).await }

    pub async fn estimate_upgrade(&self, subscription: &str, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        let request = self.client.request(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade", "estimate"])?;
        self.client.write(request.json(&serde_json::json!({ "item_price_id": price }))).await.map(|(_, estimate)| estimate)
    }

    pub async fn upgrade(&self, subscription: &str, upgrade: &Upgrade<'_>) -> Result<Order, ProviderError> {
        self.client.write(self.client.request(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade"])?.json(upgrade)).await.map(|(_, order)| order)
    }

    async fn set_up(&self, id: NonZero<u64>, setup: &Setup<'_>) -> Result<VirtualMachine, ProviderError> {
        let (_, server) = self.client.write::<VirtualMachine>(self.vm(Method::POST, id, &["setup"])?.json(setup)).await?;
        (server.id == id).then_some(server).ok_or_else(|| ProviderError::sdk(PROVIDER, "match the VPS setup")(format!("the response did not identify VPS {id}")).unconfirmed())
    }

    pub async fn server(&self, id: NonZero<u64>) -> Result<Option<VirtualMachine>, ProviderError> {
        match self.client.find::<VirtualMachine>(["vps", "v1", "virtual-machines", &id.to_string()]).await? {
            Some(server) if server.id != id => Err(ProviderError::sdk(PROVIDER, "read the VPS ID")(format!("requested VPS {id}, received {}", server.id))),
            server => Ok(server),
        }
    }

    async fn ordered_machine(&self, owner: Uuid, prior: Option<&Creation>, subscription: Option<&str>) -> Result<Option<VirtualMachine>, ProviderError> {
        let requested = prior.and_then(|receipt| receipt.machine);
        let same = |server: &VirtualMachine| match subscription.zip(server.subscription_id.as_deref()) {
            Some((expected, actual)) => expected == actual,
            None => is_owned(server, owner) || Some(server.id) == requested,
        };
        match requested {
            Some(id) => self
                .server(id)
                .await?
                .map(|server| same(&server).then_some(server).ok_or_else(|| ProviderError::sdk(PROVIDER, "recover the purchased VPS")(format!("{id} reports another subscription"))))
                .transpose(),
            None => self
                .list()
                .await?
                .into_iter()
                .filter(same)
                .unique_by(|server| server.id)
                .at_most_one()
                .map_err(|_| ProviderError::sdk(PROVIDER, "recover the purchased VPS")(format!("{owner} is associated with multiple VPS instances"))),
        }
    }

    async fn plan_name(&self, observed: &str) -> Result<String, ProviderError> {
        let catalog = self.plans.get_or_try_init(async || offers::hostinger::plans(&self.client).await).await?;
        if catalog.iter().any(|plan| plan.id.as_deref() == Some(observed)) {
            return Ok(observed.to_owned());
        }
        catalog
            .iter()
            .filter(|plan| plan.name.as_deref() == Some(observed))
            .filter_map(|plan| plan.id.as_deref())
            .unique()
            .at_most_one()
            .map_err(|_| ProviderError::ambiguous(PROVIDER, format!("VPS plan {observed}")))?
            .map(str::to_owned)
            .ok_or_else(|| ProviderError::configuration(PROVIDER, observed, "the VPS catalog does not list the plan"))
    }

    fn vm(&self, method: Method, id: NonZero<u64>, suffix: &[&str]) -> Result<RequestBuilder, ProviderError> {
        self.client.request(method, ["vps", "v1", "virtual-machines", &id.to_string()].into_iter().chain(suffix.iter().copied()))
    }

    fn setup<'input>(&self, launch: &Launch, hostname: &'input str, ssh_keys: &'input [&'input str]) -> Result<Setup<'input>, ProviderError> {
        let data_center = self.data_center.ok_or_else(|| ProviderError::configuration(PROVIDER, &self.plan, "a VPS order needs a data center"))?;
        Ok(Setup { template: launch.template, data_center, hostname, ssh_keys, post_install_script: launch.post_install_script })
    }
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub price: String,
    pub template: NonZero<u64>,
    pub payment_method: Option<NonZero<u64>>,
    pub post_install_script: Option<NonZero<u64>>,
}

#[derive(Debug, Serialize)]
struct Setup<'input> {
    #[serde(rename = "template_id")]
    template: NonZero<u64>,
    #[serde(rename = "data_center_id")]
    data_center: NonZero<u64>,
    hostname: &'input str,
    ssh_keys: &'input [&'input str],
    #[serde(rename = "post_install_script_id", skip_serializing_if = "Option::is_none")]
    post_install_script: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creation {
    pub order: Option<Order>,
    pub machine: Option<NonZero<u64>>,
    pub pending_payment: bool,
    pub owner: Uuid,
    pub setup_started: bool,
}

impl From<Creation> for super::Creation {
    fn from(held: Creation) -> Self { Self::Hostinger(held) }
}

impl<'held> TryFrom<&'held super::Creation> for &'held Creation {
    type Error = ProviderError;

    fn try_from(creation: &'held super::Creation) -> Result<Self, Self::Error> {
        match creation {
            super::Creation::Hostinger(held) => Ok(held),
            super::Creation::Instance(held) => Err(ProviderError::configuration(PROVIDER, &held.id, "the recorded creation is not a Hostinger order")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub id: Option<NonZero<u64>>,
    pub subscription_id: Option<String>,
    pub status: Option<String>,
    pub currency: Option<String>,
    pub total: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VirtualMachine {
    pub id: NonZero<u64>,
    pub state: Option<String>,
    pub plan: Option<String>,
    pub hostname: Option<String>,
    pub subscription_id: Option<String>,
    pub cpus: Option<u32>,
    pub memory: Option<u64>,
    pub disk: Option<u64>,
    pub data_center_id: Option<NonZero<u64>>,
    ipv4: Option<Vec<Address>>,
    ipv6: Option<Vec<Address>>,
}

#[derive(Debug, Clone, Deserialize)]
struct Address {
    address: Option<IpAddr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Start,
    Stop,
    Restart,
    CreateSnapshot,
    RestoreSnapshot,
    DeleteSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionId {
    pub machine: NonZero<u64>,
    pub action: NonZero<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub id: NonZero<u64>,
    pub name: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OngoingAction {
    #[serde(rename = "data")]
    pub action: Option<Action>,
    pub actions_lock: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Rebuild<'input> {
    #[serde(rename = "template_id")]
    pub template: NonZero<u64>,
    #[serde(rename = "post_install_script_id", skip_serializing_if = "Option::is_none")]
    pub post_install_script: Option<NonZero<u64>>,
    pub ssh_keys: &'input [&'input str],
}

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    pub id: NonZero<u64>,
    pub restore_time: Option<u64>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub created_at: Option<jiff::Timestamp>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub expires_at: Option<jiff::Timestamp>,
}

#[derive(Debug, Serialize)]
pub struct Upgrade<'input> {
    #[serde(rename = "item_price_id")]
    pub price: &'input str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "payment_method_id")]
    pub payment_method: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpgradeEstimate {
    pub currency: String,
    pub subtotal: i64,
    pub discount: i64,
    pub tax: i64,
    pub total: i64,
    pub credits_applied: i64,
    pub amount_due: i64,
}

#[derive(Deserialize)]
struct Subscription {
    id: String,
    status: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn host_name(owner: Uuid) -> String { format!("vm-{}", owner.simple()) }

fn is_owned(server: &VirtualMachine, owner: Uuid) -> bool { server.hostname.as_deref().is_some_and(|hostname| hostname.eq_ignore_ascii_case(&host_name(owner))) }

fn is_configured(server: &VirtualMachine, owner: Uuid) -> bool { is_owned(server, owner) && matches!(server.state.as_deref(), Some("running" | "stopped")) }
