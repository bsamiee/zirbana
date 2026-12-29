use core::{future::ready, net::IpAddr, num::NonZero};
use std::{error::Report, sync::Arc};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::hostinger::{Client, Subscription, cents};
use zirbana_accounts::http::{Response, omit_nulls, pages};
use zirbana_accounts::{Discovery, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Replay, Scope, Submission, observed_with};

use super::{BootDisk, Capabilities, Change, DiskRetention, Machine, MachineDisk, Power, PowerState, Removal, Request};
use crate::hardware::Hardware;
use crate::offers::hostinger::Plan;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Hostinger;

const SERVERS: [&str; 3] = ["vps", "v1", "virtual-machines"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ORDERING]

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
    Action { machine: String, action: NonZero<u64>, hostname: Option<String> },
    Purchase { order: Order, machine: Option<NonZero<u64>>, setup: Setup },
    Upgrade { order: Order, machine: String, from: Option<String> },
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

    fn payment(&self, meanwhile: &str) -> Progress {
        match self.status {
            OrderStatus::Completed => Progress::Pending { after: None },
            OrderStatus::Open | OrderStatus::Refused => Progress::Awaiting(format!("Hostinger order {} awaits payment. {meanwhile}", self.id)),
        }
    }
}

#[derive(Deserialize)]
struct Purchased {
    #[serde(flatten)]
    pending: Option<Order>,
    order: Option<Order>,
    virtual_machine: Option<Started>,
}

#[derive(Deserialize)]
struct Started {
    id: NonZero<u64>,
    state: Option<String>,
}

// --- [RESOURCES]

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

    fn is_ready(&self) -> bool { self.power().is_settled() && !self.is_locked() }

    fn identified(&self) -> Observation<()> {
        let id = self.id.to_string();
        let location = Location { region: self.data_center_id.map(|center| center.to_string()), zone: None };
        Observation { name: self.hostname.clone(), location, ..Observation::new(id.clone(), id, self.owner(), self.is_ready(), ()) }
    }

    fn subscription(&self) -> Result<&str, ProviderError> { self.subscription_id.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("VPS {}", self.id))) }
}

#[derive(Deserialize)]
struct Address {
    address: Option<IpAddr>,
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

// --- [ACCOUNT]

#[derive(Debug, Clone)]
pub struct Account {
    pub client: Client,
    location: Location,
    pub(crate) catalog: Arc<OnceCell<Vec<Plan>>>,
}

impl Account {
    #[must_use]
    pub fn new(client: Client, data_center: Option<NonZero<u64>>) -> Self { Self { client, location: Location { region: data_center.map(|id| id.to_string()), zone: None }, catalog: Arc::default() } }

    pub async fn rebuild(&self, machine: &Observation<Machine>, template: NonZero<u64>, post_install_script: Option<NonZero<u64>>, public_key: &str) -> Result<Operation, ProviderError> {
        let body = omit_nulls(json!({ "template_id": template, "post_install_script_id": post_install_script, "ssh_keys": [public_key] }));
        self.act(machine, "recreate", &body, machine.name.clone()).await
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
        .try_collect()
        .await
    }

    pub async fn restore_backup(&self, machine: &Observation<Machine>, backup: NonZero<u64>) -> Result<Operation, ProviderError> { self.submit(machine, &format!("backups/{backup}/restore")).await }

    pub async fn estimate_upgrade(&self, machine: &Observation<Machine>, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        let server = self.current(machine).await?;
        self.client.ask(["billing", "v1", "subscriptions", server.subscription()?, "upgrade", "estimate"], &json!({ "item_price_id": price })).await
    }

    pub async fn upgrade(&self, machine: &Observation<Machine>, price: &str, payment_method: Option<NonZero<u64>>) -> Result<Operation, ProviderError> {
        let server = self.current(machine).await?;
        let body = omit_nulls(json!({ "item_price_id": price, "payment_method_id": payment_method }));
        let order: Order = self.client.write(Method::POST, ["billing", "v1", "subscriptions", server.subscription()?, "upgrade"], &body).await?;
        Ok(Receipt::Upgrade { order: order.accepted()?, machine: machine.identity.id.clone(), from: server.plan }.into())
    }

    pub async fn set_renewal(&self, machine: &Observation<Machine>, renews: bool) -> Result<Subscription, ProviderError> { self.renew(self.current(machine).await?.subscription()?, renews).await }

    async fn renew(&self, subscription: &str, renews: bool) -> Result<Subscription, ProviderError> {
        let (method, state) = if renews { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let request = self.client.request(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", state])?;
        match self.client.send(request).await.and_then(Response::decode).map_err(ProviderError::mutation) {
            Err(error) => self.find_subscription(subscription).await.ok().flatten().filter(|held| held.is_auto_renewed == Some(renews)).ok_or(error),
            renewed => renewed,
        }
    }

    async fn find_subscription(&self, id: &str) -> Result<Option<Subscription>, ProviderError> { Ok(self.client.subscriptions().await?.into_iter().find(|held| held.id == id)) }

    pub async fn awaiting_setup(&self, since: Timestamp) -> Result<Vec<Observation<Machine>>, ProviderError> {
        let awaiting = |native: Value| {
            let server = PROVIDER.decode::<VirtualMachine>(&native)?;
            Ok((server.state == "initial" && server.created_at.is_none_or(|at| at >= since)).then_some(native))
        };
        let machines = Natives::<Value>::rows(self, (), None).try_filter_map(|native| ready(awaiting(native)));
        machines.and_then(|native| <Machine as Kind<Self>>::observe(self, native)).try_collect().await
    }

    pub async fn set_up(&self, machine: &Observation<Machine>, request: &Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = machine.identity.id.as_str();
        request.size.matches(&machine.observed, PROVIDER).ok_or_else(|| PROVIDER.refuse(id, "its plan is another than the request names, or was not read"))?;
        self.install(id, &self.setup(request, owner)?).await?;
        Ok(Submission::new(id, None))
    }

    fn setup(&self, request: &Request<'_>, owner: Uuid) -> Result<Setup, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let is_plain = request.network.is_none() && request.boot == BootDisk::default();
        is_plain.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the plan fixes a VPS's network and disk")))?;
        (request.port.is_none() || launch.post_install_script.is_some())
            .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Hostinger sets no SSH port. Name a post-install script that does, or leave the port out")))?;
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

    async fn ensure_hostname(&self, server: &VirtualMachine, hostname: &str) -> Result<Progress, ProviderError> {
        match (server.is_ready(), server.is_named(hostname)) {
            (true, true) => Ok(Progress::Finished),
            (true, false) => self.client.submit(Method::PUT, path(&server.id.to_string(), "hostname"), Some(&json!({ "hostname": hostname }))).await.map(|()| Progress::Pending { after: None }),
            (false, _) => Ok(Progress::Pending { after: None }),
        }
    }

    async fn servers(&self) -> Result<Vec<VirtualMachine>, ProviderError> { self.client.get(SERVERS, &[]).await }

    async fn server(&self, id: &str) -> Result<Option<VirtualMachine>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn current(&self, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
        let current = self.server(&machine.identity.id).await?.map(|server| server.identified().map(|()| server));
        machine.confirm(PROVIDER, current).map(|current| current.observed)
    }

    async fn submit(&self, machine: &Observation<Machine>, action: &str) -> Result<Operation, ProviderError> { self.act(machine, action, &json!({}), None).await }

    async fn act(&self, machine: &Observation<Machine>, action: &str, body: &Value, hostname: Option<String>) -> Result<Operation, ProviderError> {
        let started: Started = self.client.write(Method::POST, path(&machine.identity.id, action), body).await?;
        Ok(Receipt::Action { machine: machine.identity.id.clone(), action: started.id, hostname }.into())
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn progress(&self, receipt: &zirbana_accounts::OperationReceipt) -> Result<Progress, ProviderError> {
        let gone = |machine: &str| Progress::Failed { reason: format!("VPS {machine} no longer exists") };
        match receipt.decode(PROVIDER)? {
            Receipt::Action { machine, action, hostname } => {
                let found = self.client.find::<Started>(path(&machine, &format!("actions/{action}"))).await?;
                match (found.map(|found| found.state.unwrap_or_default()).as_deref(), hostname) {
                    (None, _) => Ok(Progress::Expired),
                    (Some("success"), None) => Ok(Progress::Finished),
                    (Some("success"), Some(hostname)) => match self.server(&machine).await? {
                        None => Ok(gone(&machine)),
                        Some(server) => self.ensure_hostname(&server, &hostname).await,
                    },
                    (Some(state @ ("error" | "cancelled")), _) => Ok(Progress::Failed { reason: format!("action {action} on VPS {machine} is {state}") }),
                    (Some(_), _) => Ok(Progress::Pending { after: None }),
                }
            }
            Receipt::Purchase { order, machine, setup } => {
                let (number, hostname, servers) = (order.id, setup.hostname.as_str(), self.servers().await?);
                let is_bought = |server: &VirtualMachine| match (machine, order.subscription_id.as_ref()) {
                    (Some(id), _) => server.id == id,
                    (None, Some(id)) => server.subscription_id.as_ref() == Some(id),
                    (None, None) => server.is_named(hostname),
                };
                let bought = PROVIDER.unique(format_args!("order {number}"), servers.into_iter().filter(is_bought))?;
                match bought.as_ref().map(|server| (server, server.state.as_str(), server.power())) {
                    None => {
                        let paid = OptionFuture::from(order.subscription_id.as_deref().map(|id| self.find_subscription(id))).await.transpose()?.flatten();
                        Ok(match paid.and_then(|paid| paid.status).as_deref() {
                            Some(state @ ("cancelled" | "transferred")) => Progress::Failed { reason: format!("the subscription of order {number} is {state}") },
                            _ => order.payment(&format!("If its VPS already waits for setup in hPanel, set it up there with the hostname {hostname}")),
                        })
                    }
                    Some((server, ..))
                        if server.data_center_id.is_some_and(|id| id != setup.data_center_id)
                            || server.subscription_id.as_ref().zip(order.subscription_id.as_ref()).is_some_and(|(live, paid)| live != paid) =>
                        Err(PROVIDER.refuse(server.id, Refusal::Replaced)),
                    Some((server, state, PowerState::Deleting | PowerState::Deleted)) => Ok(Progress::Failed { reason: format!("VPS {} of order {number} is {state}", server.id) }),
                    Some((server, state @ "error", _) | (server, state, PowerState::Suspended)) =>
                        Ok(Progress::Awaiting(format!("VPS {} of order {number} is in state {state}. Finish its setup or restore it in hPanel", server.id))),
                    Some((server, "initial", _)) if !server.is_locked() && !server.is_named(hostname) => self.install(&server.id.to_string(), &setup).await.map(|()| Progress::Pending { after: None }),
                    Some((server, ..)) => self.ensure_hostname(server, hostname).await,
                }
            }
            Receipt::Upgrade { order, machine, from } => Ok(match self.server(&machine).await? {
                None => gone(&machine),
                Some(server) if server.plan == from => order.payment(&format!("VPS {machine} keeps its plan until then")),
                Some(server) if server.is_ready() => Progress::Finished,
                Some(_) => Progress::Pending { after: None },
            }),
            Receipt::Ending { machine, subscription } => Ok(match self.server(&machine).await?.map(|server| server.power()) {
                None | Some(PowerState::Deleted) => Progress::Finished,
                Some(_) => match self.find_subscription(&subscription).await? {
                    Some(Subscription { is_auto_renewed: Some(true), .. }) => Progress::Failed { reason: format!("VPS {machine} stays, as subscription {subscription} still renews") },
                    ending => Progress::Ending { at: ending.and_then(|held| held.expires_at) },
                },
            }),
        }
    }
}

#[async_trait]
impl Natives<Value> for Account {
    type Endpoint = ();

    fn rows(&self, (): (), lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Value, ProviderError>> {
        let owner = lookup.and_then(|lookup| if let Lookup::Owner(owner) = lookup { Some(Owner::Request(owner)) } else { None });
        let machines = stream::once(self.client.get::<Vec<Value>>(SERVERS, &[])).map_ok(|servers| stream::iter(servers).map(Ok)).try_flatten();
        let matching = move |native: Value| {
            let is_match = owner.is_none() || PROVIDER.decode::<VirtualMachine>(&native)?.owner() == owner;
            Ok(is_match.then_some(native))
        };
        machines.try_filter_map(move |native| ready(matching(native))).boxed()
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<Value>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let machine = &found.identity.id;
        let Some(server) = self.server(machine).await? else { return Ok(None) };
        let subscription = self.renew(server.subscription()?, false).await?.id;
        Ok(Some(Receipt::Ending { machine: machine.clone(), subscription }.into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Machine {
    type Native = Value;

    const ENDPOINT: () = ();
    const REPLAY: Replay = Replay::Mark;
    const MARKS: bool = false;

    fn capabilities() -> Capabilities { Capabilities { resizes: false } }

    async fn observe(account: &Account, native: Value) -> Result<Observation<Self>, ProviderError> { observed(native, account.plans().await.map_err(|error| Report::new(error).to_string())) }

    fn discover<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        let machines = Self::rows(account, lookup);
        match lookup {
            Some(_) => zirbana_accounts::observed(machines, |native| <Self as Kind<Account>>::observe(account, native)),
            None => observed_with(machines, |_| catalog(account), |native, plans| ready(observed(native, plans.map(|plans| *plans).ok_or_else(|| "the VPS catalog was not read".to_owned())))),
        }
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let setup = account.setup(&request, owner)?;
        account.quote(request.size.name(PROVIDER)?, &launch.price).await?;
        let body = omit_nulls(json!({ "item_id": launch.price, "setup": setup, "payment_method_id": launch.payment_method }));
        let Purchased { pending, order, virtual_machine } = account.client.write(Method::POST, SERVERS, &body).await?;
        let order = order.or(pending).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the VPS order").unconfirmed())?.accepted()?;
        let machine = virtual_machine.map(|assigned| assigned.id);
        Ok(Submission { id: machine.map(|id| id.to_string()), operation: Some(Receipt::Purchase { order, machine, setup }.into()) })
    }

    async fn apply(account: &Account, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let action = match change {
            Change::Power(Power::On) => Ok("start"),
            Change::Power(Power::Off) => Ok("stop"),
            Change::Power(Power::Cut) => Err("Hostinger has one way to stop a VPS. Turn it off instead"),
            Change::Resize(_) => Err("a larger plan is bought and none is smaller. Estimate the upgrade of its subscription, then order it"),
            Change::Retain(_) => Err("a VPS's disk goes with it"),
        };
        let action = action.map_err(|reason| PROVIDER.refuse(&found.identity.id, Refusal::Unsupported(reason)))?;
        account.submit(found, action).await.map(Some)
    }
}

async fn catalog(account: &Account) -> Result<&[Plan], ProviderError> { account.plans().await.map_err(ProviderError::unread("the VPS catalog")) }

fn observed(native: Value, catalog: Result<&[Plan], String>) -> Result<Observation<Machine>, ProviderError> {
    let server = PROVIDER.decode::<VirtualMachine>(native)?;
    let id = server.id;
    let identified = server.identified();
    let power = server.power();
    let failure = (server.state == "error").then(|| format!("VPS {id} is in state error. Finish its setup or restore it in hPanel"));
    let size = |plans: &[Plan]| {
        let sold = plans.iter().filter(|sold| [&sold.id, &sold.name].into_iter().flatten().any(|text| Some(text) == server.plan.as_ref()));
        sold.filter_map(|sold| sold.id.clone()).unique().exactly_one().ok().or_else(|| server.plan.clone())
    };
    let (size, warning) = catalog.map_or_else(|unread| (None, Some(unread)), |plans| (size(plans), None));
    let observed = Machine {
        state: server.state,
        power,
        size,
        hardware: Hardware { warning, ..Hardware::sized(server.cpus, server.memory) },
        disks: vec![MachineDisk { retention: DiskRetention::Delete, boot: true, .. }],
        public: server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect(),
        removal: Removal::TermEnd,
        ..
    };
    Ok(Observation { failure, ..identified.map(|()| observed) })
}

fn path<'path>(machine: &'path str, rest: &'path str) -> impl Iterator<Item = &'path str> { SERVERS.into_iter().chain([machine]).chain(rest.split('/')) }
