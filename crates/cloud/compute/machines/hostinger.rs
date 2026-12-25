use core::net::IpAddr;
use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::{self, OptionFuture};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::hostinger::{Client, Subscription, cents};
use zirbana_accounts::http::{Response, pages, stated};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{BootDisk, Change, Machine, MachineDisk, Power, PowerState, Request};
use crate::hardware::Hardware;
use crate::offers::hostinger::{Plan, plans};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Hostinger;

const SERVERS: [&str; 3] = ["vps", "v1", "virtual-machines"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNTS]

#[derive(Debug, Clone)]
pub struct Account {
    pub client: Client,
    location: Location,
    plans: Arc<OnceCell<Vec<Plan>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub price: String,
    pub template: NonZero<u64>,
    pub payment_method: Option<NonZero<u64>>,
    pub post_install_script: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Receipt {
    Action { machine: String, action: NonZero<u64> },
    Rebuild { machine: String, action: NonZero<u64>, hostname: Option<String> },
    Purchase { order: Order, machine: Option<NonZero<u64>>, setup: Setup },
    Upgrade { order: Order, machine: String, plan: String },
    Ending { machine: String, subscription: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Setup {
    template_id: NonZero<u64>,
    data_center_id: NonZero<u64>,
    hostname: String,
    ssh_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    post_install_script_id: Option<NonZero<u64>>,
}

impl From<Receipt> for Operation {
    fn from(receipt: Receipt) -> Self { Self::new(PROVIDER, json!(receipt)) }
}

// --- [ANSWERS]

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Order {
    id: NonZero<u64>,
    subscription_id: Option<String>,
    #[serde(default)]
    status: OrderStatus,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OrderStatus {
    Completed,
    #[serde(alias = "failed", alias = "cancelled", alias = "refunded", alias = "fraud_refund")]
    Refused,
    #[default]
    #[serde(other)]
    Open,
}

impl Order {
    fn accepted(self) -> Result<Self, ProviderError> {
        match self.status {
            OrderStatus::Refused =>
                Err(PROVIDER.refuse(format_args!("order {}", self.id), "its payment was refused or returned, so it brings nothing. Settle the payment method before ordering again")),
            OrderStatus::Completed | OrderStatus::Open => Ok(self),
        }
    }
}

#[derive(Deserialize)]
struct Purchased {
    #[serde(flatten)]
    pending: Option<Order>,
    order: Option<Order>,
    virtual_machine: Option<Assigned>,
}

#[derive(Deserialize)]
struct Assigned {
    id: NonZero<u64>,
}

#[derive(Deserialize)]
struct VirtualMachine {
    id: NonZero<u64>,
    #[serde(default)]
    state: String,
    actions_lock: Option<String>,
    plan: Option<String>,
    hostname: Option<String>,
    subscription_id: Option<String>,
    cpus: Option<u32>,
    memory: Option<u64>,
    data_center_id: Option<NonZero<u64>>,
    ipv4: Option<Vec<Address>>,
    ipv6: Option<Vec<Address>>,
    created_at: Option<Timestamp>,
}

impl VirtualMachine {
    fn power(&self) -> PowerState {
        match self.state.as_str() {
            "initial" | "creating" | "starting" | "recreating" | "restoring" | "unsuspending" => PowerState::Starting,
            "running" => PowerState::Running,
            "stopping" | "suspending" | "stopping_recovery" => PowerState::Stopping,
            "stopped" => PowerState::Stopped,
            "suspended" => PowerState::Suspended,
            "destroying" => PowerState::Deleting,
            "destroyed" => PowerState::Deleted,
            _ => PowerState::Unknown,
        }
    }

    fn owner(&self) -> Option<Owner> { Owner::named("vm", self.hostname.as_ref()?.to_ascii_lowercase().split('.').next()?) }

    fn is_named(&self, hostname: &str) -> bool { self.hostname.as_ref().is_some_and(|held| held.eq_ignore_ascii_case(hostname)) }

    fn is_locked(&self) -> bool { self.actions_lock.as_deref() == Some("locked") }
}

#[derive(Deserialize)]
struct Address {
    address: Option<IpAddr>,
}

#[derive(Deserialize)]
struct Action {
    id: NonZero<u64>,
    state: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Backup {
    pub id: NonZero<u64>,
    pub location: Option<String>,
    #[serde(rename(deserialize = "size"))]
    pub kilobytes: Option<u64>,
    #[serde(rename(deserialize = "restore_time"))]
    pub restore_seconds: Option<u64>,
    pub created_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Snapshot {
    pub id: NonZero<u64>,
    #[serde(rename(deserialize = "restore_time"))]
    pub restore_seconds: Option<u64>,
    pub created_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UpgradeEstimate {
    pub currency: String,
    #[serde(default, deserialize_with = "cents")]
    pub total: Option<Decimal>,
    #[serde(default, deserialize_with = "cents")]
    pub credits_applied: Option<Decimal>,
    #[serde(default, deserialize_with = "cents")]
    pub amount_due: Option<Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn path<'path>(machine: &'path str, rest: &'path str) -> impl Iterator<Item = &'path str> { SERVERS.into_iter().chain([machine]).chain(rest.split('/')) }

impl Account {
    #[must_use]
    pub fn new(client: Client, data_center: Option<NonZero<u64>>) -> Self { Self { client, location: Location { region: data_center.map(|id| id.to_string()), zone: None }, plans: Arc::default() } }

    // --- [CONTENT]

    pub async fn rebuild(&self, machine: &Observation<Machine>, template: NonZero<u64>, post_install_script: Option<NonZero<u64>>, public_key: &str) -> Result<Operation, ProviderError> {
        let body = stated(json!({ "template_id": template, "post_install_script_id": post_install_script, "ssh_keys": [public_key] }));
        let action = self.act(machine, "recreate", &body).await?;
        Ok(Receipt::Rebuild { machine: machine.identity.id.clone(), action, hostname: machine.name.clone() }.into())
    }

    pub async fn snapshot(&self, machine: &Observation<Machine>) -> Result<Option<Snapshot>, ProviderError> { self.client.find(path(&machine.identity.id, "snapshot")).await }

    pub async fn take_snapshot(&self, machine: &Observation<Machine>, replaced: Option<NonZero<u64>>) -> Result<Operation, ProviderError> {
        let is_free = self.snapshot(machine).await?.is_none_or(|held| Some(held.id) == replaced);
        is_free.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::State("a VPS keeps one snapshot. Name the one it holds to replace it")))?;
        self.submit(machine, "snapshot").await
    }

    pub async fn restore_snapshot(&self, machine: &Observation<Machine>) -> Result<Operation, ProviderError> { self.submit(machine, "snapshot/restore").await }

    pub async fn backups(&self, machine: &Observation<Machine>) -> Result<Vec<Backup>, ProviderError> {
        #[derive(Deserialize)]
        struct Page {
            data: Vec<Backup>,
            meta: Meta,
        }

        #[derive(Deserialize)]
        struct Meta {
            per_page: u64,
            total: u64,
        }

        pages(PROVIDER, 1_u64, async |page| {
            let Page { data, meta } = self.client.get(path(&machine.identity.id, "backups"), &[("page", page.to_string().as_str())]).await?;
            Ok((data, Ok((page.saturating_mul(meta.per_page) < meta.total).then(|| page + 1))))
        })
        .try_concat()
        .await
    }

    pub async fn restore_backup(&self, machine: &Observation<Machine>, backup: NonZero<u64>) -> Result<Operation, ProviderError> { self.submit(machine, &format!("backups/{backup}/restore")).await }

    // --- [SUBSCRIPTIONS]

    pub async fn estimate_upgrade(&self, machine: &Observation<Machine>, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        let subscription = self.paying(machine).await?;
        self.client.ask(["billing", "v1", "subscriptions", &subscription, "upgrade", "estimate"], &json!({ "item_price_id": price })).await
    }

    pub async fn upgrade(&self, machine: &Observation<Machine>, price: &str, payment_method: Option<NonZero<u64>>) -> Result<Operation, ProviderError> {
        let (subscription, plans) = future::join(self.paying(machine), plans(&self.client)).await;
        let plan = plans?.into_iter().find(|plan| plan.sells(price)).and_then(|plan| plan.id).ok_or_else(|| PROVIDER.refuse(price, "the VPS catalog sells no plan at that price"))?;
        let body = stated(json!({ "item_price_id": price, "payment_method_id": payment_method }));
        let order: Order = self.client.write(Method::POST, ["billing", "v1", "subscriptions", &subscription?, "upgrade"], &body).await?;
        Ok(Receipt::Upgrade { order: order.accepted()?, machine: machine.identity.id.clone(), plan }.into())
    }

    pub async fn set_renewal(&self, machine: &Observation<Machine>, renews: bool) -> Result<Subscription, ProviderError> { self.renew(&self.paying(machine).await?, renews).await }

    async fn renew(&self, subscription: &str, renews: bool) -> Result<Subscription, ProviderError> {
        let (method, state) = if renews { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let request = self.client.request(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", state])?;
        self.client.send(request).await.and_then(Response::decode).map_err(ProviderError::mutation)
    }

    async fn paying(&self, machine: &Observation<Machine>) -> Result<String, ProviderError> {
        self.subscription(&machine.identity.id).await?.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Absent))
    }

    async fn subscription(&self, machine: &str) -> Result<Option<String>, ProviderError> {
        let found = self.server(machine).await?;
        found.map(|server| server.subscription_id.ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("VPS {machine}")))).transpose()
    }

    // --- [PURCHASES]

    pub async fn awaiting_setup(&self, since: Timestamp) -> Result<Vec<Observation<Machine>>, ProviderError> {
        let bought = self.servers().await?.into_iter().filter(|server| server.state == "initial" && server.created_at.is_none_or(|at| at >= since));
        stream::iter(bought).then(|server| self.observe(server)).try_collect().await
    }

    pub async fn set_up(&self, machine: &Observation<Machine>, request: &Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = machine.identity.id.as_str();
        request.size.matches(&machine.observed, PROVIDER).ok_or_else(|| PROVIDER.refuse(id, "it was bought with another plan than the request names"))?;
        self.install(id, &self.setup(request, request.launch(PROVIDER)?, owner)?).await?;
        Ok(Submission::new(id, None))
    }

    fn setup(&self, request: &Request<'_>, launch: &Launch, owner: Uuid) -> Result<Setup, ProviderError> {
        let is_plain = request.network.is_none() && request.boot == BootDisk::default();
        is_plain.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the plan fixes a VPS's network and disk")))?;
        Ok(Setup {
            template_id: launch.template,
            data_center_id: self.region()?.parse().map_err(ProviderError::sdk(PROVIDER, "read the data center ID"))?,
            hostname: format!("{}.internal", Owner::name("vm", owner)),
            ssh_keys: vec![request.public_key.to_owned()],
            post_install_script_id: launch.post_install_script,
        })
    }

    async fn install(&self, machine: &str, setup: &Setup) -> Result<(), ProviderError> {
        match self.client.submit(Method::POST, path(machine, "setup"), Some(setup)).await {
            Ok(()) => Ok(()),
            Err(error) => self.server(machine).await.ok().flatten().is_some_and(|server| server.is_named(&setup.hostname)).ok_or(error),
        }
    }

    async fn follow_purchase(&self, order: &Order, machine: Option<NonZero<u64>>, setup: &Setup) -> Result<Progress, ProviderError> {
        let (number, hostname) = (order.id, setup.hostname.as_str());
        let is_bought = |server: &VirtualMachine| Some(server.id) == machine || order.subscription_id.is_some() && server.subscription_id == order.subscription_id || server.is_named(hostname);
        let servers = self.servers().await?;
        let bought = PROVIDER.unique(format_args!("order {number}"), servers.into_iter().filter(is_bought))?;
        match bought {
            None => self.follow_payment(order, &format!("If its VPS already waits for setup in hPanel, set it up there with the hostname {hostname}")).await,
            Some(server) => self.follow_setup(number, &server, machine.is_some(), setup).await,
        }
    }

    async fn follow_setup(&self, number: NonZero<u64>, server: &VirtualMachine, is_recorded: bool, setup: &Setup) -> Result<Progress, ProviderError> {
        let (id, state, hostname) = (server.id, server.state.as_str(), setup.hostname.as_str());
        let is_named = server.is_named(hostname);
        Ok(match (state, server.power()) {
            (_, PowerState::Deleting | PowerState::Deleted) => Progress::Failed { reason: format!("VPS {id} of order {number} is {state}") },
            ("error", _) | (_, PowerState::Suspended) => Progress::Awaiting(format!("VPS {id} of order {number} is in state {state}. Finish its setup or restore it in hPanel")),
            _ if server.is_locked() => Progress::Pending { after: None },
            (_, PowerState::Running | PowerState::Stopped) if let Some(center) = server.data_center_id.filter(|center| *center != setup.data_center_id) =>
                Progress::Awaiting(format!("VPS {id} of order {number} runs in data center {center}. Move it to {} in hPanel, which reinstalls it", setup.data_center_id)),
            (_, PowerState::Running | PowerState::Stopped) if !is_named && !is_recorded => Progress::Awaiting(format!("VPS {id} of order {number} has another hostname. Name it {hostname} in hPanel")),
            (_, PowerState::Running | PowerState::Stopped) => Progress::Finished,
            ("initial", _) if !is_named => {
                self.install(&id.to_string(), setup).await?;
                Progress::Pending { after: None }
            }
            _ => Progress::Pending { after: None },
        })
    }

    async fn follow_upgrade(&self, order: &Order, machine: &str, plan: &str) -> Result<Progress, ProviderError> {
        match OptionFuture::from(self.server(machine).await?.map(|server| self.observe(server))).await.transpose()? {
            None => Ok(Progress::Failed { reason: format!("VPS {machine} no longer exists") }),
            Some(found) if found.ready && found.observed.size == plan => Ok(Progress::Finished),
            Some(_) => self.follow_payment(order, &format!("VPS {machine} keeps its plan until then")).await,
        }
    }

    async fn follow_payment(&self, order: &Order, remedy: &str) -> Result<Progress, ProviderError> {
        let paid = match order.subscription_id.as_deref() {
            Some(id) => self.subscribed(id).await?,
            None => None,
        };
        Ok(match (paid.as_ref().and_then(|paid| paid.status.as_deref()), order.status) {
            (Some(state @ ("cancelled" | "transferred")), _) => Progress::Failed { reason: format!("the subscription of order {} is {state}", order.id) },
            (_, OrderStatus::Completed) => Progress::Pending { after: None },
            _ => Progress::Awaiting(format!("Hostinger order {} awaits payment. {remedy}", order.id)),
        })
    }

    async fn follow_ending(&self, machine: &str, subscription: &str) -> Result<Progress, ProviderError> {
        match self.server(machine).await?.map(|server| server.power()) {
            None | Some(PowerState::Deleted) => Ok(Progress::Finished),
            Some(_) => Ok(Progress::Awaiting(match self.subscribed(subscription).await? {
                Some(Subscription { is_auto_renewed: Some(true), .. }) => format!("VPS {machine} stays while subscription {subscription} renews. Turn its renewal off"),
                Some(Subscription { expires_at: Some(end), .. }) => format!("VPS {machine} is paid until {end}, when subscription {subscription} ends"),
                _ => format!("VPS {machine} ends with subscription {subscription}, which no longer renews"),
            })),
        }
    }

    async fn subscribed(&self, id: &str) -> Result<Option<Subscription>, ProviderError> { Ok(self.client.subscriptions().await?.into_iter().find(|held| held.id == id)) }

    // --- [MACHINES]

    async fn servers(&self) -> Result<Vec<VirtualMachine>, ProviderError> { self.client.get(SERVERS, &[]).await }

    async fn server(&self, id: &str) -> Result<Option<VirtualMachine>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn observe(&self, server: VirtualMachine) -> Result<Observation<Machine>, ProviderError> {
        let (id, power, owner, is_locked) = (server.id.to_string(), server.power(), server.owner(), server.is_locked());
        let catalog = self.plans.get_or_try_init(async || plans(&self.client).await).await?;
        let plan = server.plan.unwrap_or_default();
        let listed = catalog.iter().filter(|listed| [&listed.id, &listed.name].into_iter().any(|text| text.as_deref() == Some(plan.as_str())));
        let size = listed.filter_map(|listed| listed.id.clone()).unique().exactly_one().ok();
        let observed = Machine {
            state: server.state,
            power,
            size: size.unwrap_or(plan),
            hardware: Hardware::sized(server.cpus, server.memory),
            disks: vec![MachineDisk::ephemeral()],
            interfaces: Vec::new(),
            public: server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect(),
            private: Vec::new(),
        };
        let location = Location { region: server.data_center_id.map(|center| center.to_string()), zone: None };
        Ok(Observation { name: server.hostname, location, ..Observation::new(id.clone(), id, owner, power.is_settled() && !is_locked, observed) })
    }

    async fn submit(&self, machine: &Observation<Machine>, action: &str) -> Result<Operation, ProviderError> {
        let started = self.act(machine, action, &json!({})).await?;
        Ok(Receipt::Action { machine: machine.identity.id.clone(), action: started }.into())
    }

    async fn act(&self, machine: &Observation<Machine>, action: &str, body: &Value) -> Result<NonZero<u64>, ProviderError> {
        let started: Action = self.client.write(Method::POST, path(&machine.identity.id, action), body).await?;
        Ok(started.id)
    }

    async fn follow_action(&self, machine: &str, action: NonZero<u64>) -> Result<Progress, ProviderError> {
        let found = self.client.find::<Action>(path(machine, &format!("actions/{action}"))).await?;
        Ok(match found.map(|found| found.state.unwrap_or_default()) {
            None => Progress::Expired,
            Some(state) if state == "success" => Progress::Finished,
            Some(state) if matches!(state.as_str(), "error" | "cancelled") => Progress::Failed { reason: format!("action {action} on VPS {machine} is {state}") },
            Some(_) => Progress::Pending { after: None },
        })
    }

    async fn follow_rebuild(&self, machine: &str, hostname: Option<&str>) -> Result<Progress, ProviderError> {
        match (self.server(machine).await?, hostname) {
            (None, _) => Ok(Progress::Failed { reason: format!("VPS {machine} no longer exists") }),
            (Some(server), _) if server.is_locked() => Ok(Progress::Pending { after: None }),
            (Some(server), Some(hostname)) if !server.is_named(hostname) => {
                self.client.submit(Method::PUT, path(machine, "hostname"), Some(&json!({ "hostname": hostname }))).await?;
                Ok(Progress::Pending { after: None })
            }
            (Some(_), _) => Ok(Progress::Finished),
        }
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match operation.receipt(PROVIDER)? {
            Receipt::Action { machine, action } => self.follow_action(&machine, action).await,
            Receipt::Rebuild { machine, action, hostname } => match self.follow_action(&machine, action).await? {
                Progress::Finished => self.follow_rebuild(&machine, hostname.as_deref()).await,
                progress => Ok(progress),
            },
            Receipt::Purchase { order, machine, setup } => self.follow_purchase(&order, machine, &setup).await,
            Receipt::Upgrade { order, machine, plan } => self.follow_upgrade(&order, &machine, &plan).await,
            Receipt::Ending { machine, subscription } => self.follow_ending(&machine, &subscription).await,
        }
    }
}

#[async_trait]
impl Supplier<Machine> for Account {
    fn list(&self) -> Discovery<'_, Machine> { stream::once(self.servers()).map_ok(|servers| stream::iter(servers).map(Ok)).try_flatten().and_then(|server| self.observe(server)).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Machine>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => self.server(id).await?,
            Lookup::Owner(owner) => PROVIDER.unique(lookup, self.servers().await?.into_iter().filter(|server| server.owner() == Some(Owner::Request(owner))))?,
        };
        OptionFuture::from(found.map(|server| self.observe(server))).await.transpose()
    }

    fn replay(&self) -> Replay { Replay::Mark }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let setup = self.setup(&request, launch, owner)?;
        self.quote(request.size.name(PROVIDER)?, &launch.price).await?;
        let body = stated(json!({ "item_id": launch.price, "setup": setup, "payment_method_id": launch.payment_method }));
        let Purchased { pending, order, virtual_machine } = self.client.write(Method::POST, SERVERS, &body).await?;
        let order = order.or(pending).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the VPS order").unconfirmed())?.accepted()?;
        let machine = virtual_machine.map(|assigned| assigned.id);
        Ok(Submission { id: machine.map(|id| id.to_string()), operation: Some(Receipt::Purchase { order, machine, setup }.into()) })
    }

    async fn apply(&self, found: &Observation<Machine>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let action = match change {
            Change::Power(Power::On) => Ok("start"),
            Change::Power(Power::Off) => Ok("stop"),
            Change::Power(Power::Cut) => Err("Hostinger stops a VPS only gracefully"),
            Change::Resize(_) => Err("a larger plan is bought. Estimate the upgrade of its subscription, then order it"),
            Change::Retain(_) => Err("a VPS's disk goes with it"),
        };
        let action = action.map_err(|reason| PROVIDER.refuse(&found.identity.id, Refusal::Unsupported(reason)))?;
        self.submit(found, action).await.map(Some)
    }

    async fn delete(&self, found: &Observation<Machine>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let machine = found.identity.id.clone();
        match self.subscription(&machine).await? {
            None => Ok(None),
            Some(subscription) => {
                self.renew(&subscription, false).await?;
                Ok(Some(Receipt::Ending { machine, subscription }.into()))
            }
        }
    }
}
