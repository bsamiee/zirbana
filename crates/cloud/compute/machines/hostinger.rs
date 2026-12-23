use core::net::IpAddr;
use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::MIB;
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::hostinger::Client;
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{CreateRequest, DiskRetention, Instance, Machine, MachineDisk, MachineProvider, PowerState, Receipt};
use crate::hardware::Hardware;
use crate::offers::{self, Offer};
use crate::resource::{Lookup, Observation, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Hostinger;

const SERVERS: [&str; 3] = ["vps", "v1", "virtual-machines"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Machines {
    pub client: Client,
    pub plan: String,
    pub data_center: Option<NonZero<u64>>,
    pub launch: Option<Launch>,
    plans: Arc<OnceCell<Vec<offers::hostinger::Plan>>>,
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub price: String,
    pub template: NonZero<u64>,
    pub payment_method: Option<NonZero<u64>>,
    pub post_install_script: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct ActionReceipt {
    machine: NonZero<u64>,
    action: NonZero<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Purchase {
    order: Option<Order>,
    awaits_payment: bool,
    setup_started: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum PendingOrder {
    Action(ActionReceipt),
    Purchase(Purchase),
}

impl PendingOrder {
    fn purchase(held: Option<&Receipt>) -> Result<Purchase, ProviderError> {
        match held.and_then(|held| held.operation.as_ref()).map(|operation| operation.receipt(PROVIDER)).transpose()? {
            Some(Self::Purchase(purchase)) => Ok(purchase),
            Some(Self::Action(_)) | None => Ok(Purchase::default()),
        }
    }
}

impl From<PendingOrder> for Operation {
    fn from(submission: PendingOrder) -> Self { Self::new(PROVIDER, json!(submission)) }
}

#[async_trait(?Send)]
impl Scope for Machines {
    fn provider(&self) -> Provider { PROVIDER }

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError> {
        let found = match lookup {
            Lookup::Id(id) => self.server(numeric(id)?).await?,
            Lookup::Owner(owner) => self.list().await?.into_iter().filter(|server| server.owner() == Some(owner)).at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, owner))?,
        };
        Ok(found.map(VirtualMachine::describe))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let PendingOrder::Action(ActionReceipt { machine, action }) = operation.receipt(PROVIDER)? else { return Ok(Progress::Finished) };
        let (machine, action) = (machine.to_string(), action.to_string());
        let found = self.client.find::<Action>(SERVERS.into_iter().chain([machine.as_str(), "actions", &action])).await?;
        match found.map(|found| found.state) {
            None => Ok(Progress::Expired),
            Some(Some(state)) if state == "success" => Ok(Progress::Finished),
            Some(Some(state)) if matches!(state.as_str(), "error" | "cancelled") => Err(refused(&machine, "the action on the VPS failed")),
            Some(_) => Ok(Progress::Pending),
        }
    }
}

#[async_trait(?Send)]
impl MachineProvider for Machines {
    fn scope(&self) -> &dyn Scope { self }

    fn matches_size(&self, size: &str, _: &Hardware) -> bool { self.plan == size }

    async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let Some(server) = self.server(numeric(id)?).await? else { return Ok(None) };
        let missing = || ProviderError::incomplete(PROVIDER, format_args!("VPS {id}"));
        let region = server.data_center_id.ok_or_else(missing)?;
        self.data_center.is_none_or(|expected| expected == region).ok_or_else(|| refused(id, "the VPS is in another data center"))?;
        Ok(Some(Machine {
            id: server.id.to_string(),
            state: server.state.clone().ok_or_else(missing)?,
            power: server.power(),
            region: region.to_string(),
            zone: None,
            size: self.plan_id(server.plan.as_deref().ok_or_else(missing)?).await?,
            hardware: Hardware {
                vcpus: server.cpus.filter(|&cpus| cpus > 0),
                memory_bytes: server.memory.filter(|&memory| memory > 0).and_then(|memory| memory.checked_mul(MIB)),
                ..Hardware::default()
            },
            public: server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect(),
            private: Vec::new(),
        }))
    }

    async fn offer(&self, _: Timestamp) -> Result<Offer, ProviderError> { offers::hostinger::read(self).await }

    async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError> {
        #[derive(Deserialize)]
        struct PurchaseAnswer {
            order: Option<Order>,
            virtual_machine: Option<VirtualMachine>,
        }

        let launch = self.launch.as_ref().ok_or_else(|| refused(request.name, "ordering a VPS needs its launch settings"))?;
        let setup = self.setup(launch, request)?;
        offers::hostinger::price(&self.client, &self.plan, &launch.price).await?;
        let mut body = json!({ "item_id": launch.price, "setup": setup });
        if let (Some(method), Some(fields)) = (launch.payment_method, body.as_object_mut()) {
            fields.insert("payment_method_id".to_owned(), json!(method));
        }
        let response = self.client.send(self.client.request(Method::POST, SERVERS)?.json(&body)).await.map_err(ProviderError::mutation)?;
        let PurchaseAnswer { order, virtual_machine } = match response.status {
            StatusCode::ACCEPTED => response.decode().map(|order| PurchaseAnswer { order: Some(order), virtual_machine: None }),
            _ => response.decode(),
        }
        .map_err(ProviderError::mutation)?;
        (order.is_some() || virtual_machine.is_some()).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the VPS order").unconfirmed())?;
        let awaits_payment = virtual_machine.is_none();
        Ok(receipt(request.owner, virtual_machine.map(|server| server.id), Purchase { order, awaits_payment, setup_started: !awaits_payment }))
    }

    async fn find_creation(&self, owner: Uuid, held: Option<&Receipt>) -> Result<Option<Receipt>, ProviderError> {
        let purchase = PendingOrder::purchase(held)?;
        let found = self.purchased(owner, &purchase, held).await?;
        Ok(found.map(|server| {
            let started = purchase.setup_started || server.owner() == Some(owner);
            receipt(owner, Some(server.id), Purchase { awaits_payment: purchase.awaits_payment && !server.is_configured(owner), setup_started: started, ..purchase })
        }))
    }

    async fn resume(&self, request: &CreateRequest<'_>, held: &Receipt) -> Result<Receipt, ProviderError> {
        let owner = request.owner;
        let purchase = PendingOrder::purchase(Some(held))?;
        let subscription = purchase.order.as_ref().and_then(|order| order.subscription_id.as_deref());
        let server = self.purchased(owner, &purchase, Some(held)).await?;
        let Some((launch, server)) = self.launch.as_ref().zip(server).filter(|(_, server)| server.owner() != Some(owner)) else {
            return Ok(self.find_creation(owner, Some(held)).await?.unwrap_or_else(|| held.clone()));
        };
        let is_new = !purchase.setup_started && server.state.as_deref() == Some("initial") && subscription.is_some() && server.subscription_id.as_deref() == subscription;
        let is_paid =
            is_new && self.client.subscriptions().await?.iter().any(|paid| Some(paid.id.as_str()) == subscription && paid.status.as_deref().is_some_and(|state| state.eq_ignore_ascii_case("active")));
        if !is_paid {
            return Ok(receipt(owner, Some(server.id), purchase));
        }
        let path = server.id.to_string();
        let ready = match self.client.write::<VirtualMachine>(Method::POST, SERVERS.into_iter().chain([path.as_str(), "setup"]), &self.setup(launch, request)?).await {
            Err(error) if !error.rejected() => self.server(server.id).await?.filter(|current| current.owner() == Some(owner)).ok_or(error)?,
            answer => answer?,
        };
        Ok(receipt(owner, Some(server.id), Purchase { awaits_payment: purchase.awaits_payment && !ready.is_configured(owner), setup_started: true, ..purchase }))
    }

    async fn set_power(&self, machine: &Observation<Instance>, running: bool, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = numeric(&machine.identity.id)?;
        let action = self.act(Method::POST, id, if running { "start" } else { "stop" }, &Value::Null).await?;
        Ok(Some(PendingOrder::Action(ActionReceipt { machine: id, action: action.id }).into()))
    }

    async fn delete(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(refused(&machine.identity.id, "a VPS ends with its subscription")) }
}

impl Machines {
    #[must_use]
    pub fn new(client: Client, plan: String, data_center: Option<NonZero<u64>>, launch: Option<Launch>) -> Self { Self { client, plan, data_center, launch, plans: Arc::default() } }

    pub async fn list(&self) -> Result<Vec<VirtualMachine>, ProviderError> { self.client.get(SERVERS, &[]).await }

    pub async fn server(&self, id: NonZero<u64>) -> Result<Option<VirtualMachine>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id.to_string().as_str()])).await }

    pub async fn act(&self, method: Method, id: NonZero<u64>, action: &str, body: &Value) -> Result<Action, ProviderError> {
        let id = id.to_string();
        self.client.write(method, SERVERS.into_iter().chain([id.as_str()]).chain(action.split('/')), body).await
    }

    pub async fn ongoing_action(&self, id: NonZero<u64>) -> Result<OngoingAction, ProviderError> { self.client.get(SERVERS.into_iter().chain([id.to_string().as_str(), "ongoing-action"]), &[]).await }

    pub async fn snapshot(&self, id: NonZero<u64>) -> Result<Option<Snapshot>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id.to_string().as_str(), "snapshot"])).await }

    pub async fn estimate_upgrade(&self, subscription: &str, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        self.client.write(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade", "estimate"], &json!({ "item_price_id": price })).await
    }

    pub async fn upgrade(&self, subscription: &str, upgrade: &Upgrade<'_>) -> Result<Order, ProviderError> {
        self.client.write(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade"], upgrade).await
    }

    async fn purchased(&self, owner: Uuid, purchase: &Purchase, held: Option<&Receipt>) -> Result<Option<VirtualMachine>, ProviderError> {
        let known = held.and_then(|held| held.id.as_deref()).map(numeric).transpose()?;
        let subscription = purchase.order.as_ref().and_then(|order| order.subscription_id.as_deref());
        let is_ordered = |server: &VirtualMachine| match subscription.zip(server.subscription_id.as_deref()) {
            Some((expected, actual)) => expected == actual,
            None => server.owner() == Some(owner) || Some(server.id) == known,
        };
        match known {
            Some(id) => self.server(id).await?.map(|server| is_ordered(&server).then_some(server).ok_or_else(|| refused(id, "the VPS has another subscription"))).transpose(),
            None => self.list().await?.into_iter().filter(is_ordered).at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, owner)),
        }
    }

    async fn plan_id(&self, observed: &str) -> Result<String, ProviderError> {
        let catalog = self.plans.get_or_try_init(async || offers::hostinger::plans(&self.client).await).await?;
        let matching = catalog.iter().filter(|plan| [&plan.id, &plan.name].into_iter().any(|text| text.as_deref() == Some(observed))).filter_map(|plan| plan.id.clone());
        matching.unique().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, observed))?.ok_or_else(|| refused(observed, "the VPS catalog does not list the plan"))
    }

    fn setup(&self, launch: &Launch, request: &CreateRequest<'_>) -> Result<Value, ProviderError> {
        let data_center = self.data_center.ok_or_else(|| refused(&self.plan, "a VPS order needs a data center"))?;
        let hostname = format!("vm-{}", request.owner.simple());
        let mut setup = json!({ "template_id": launch.template, "data_center_id": data_center, "hostname": hostname, "ssh_keys": [request.public_key] });
        if let (Some(script), Some(fields)) = (launch.post_install_script, setup.as_object_mut()) {
            fields.insert("post_install_script_id".to_owned(), json!(script));
        }
        Ok(setup)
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

impl VirtualMachine {
    fn owner(&self) -> Option<Uuid> { self.hostname.as_deref()?.to_ascii_lowercase().strip_prefix("vm-")?.parse().ok() }

    fn is_configured(&self, owner: Uuid) -> bool { self.owner() == Some(owner) && matches!(self.power(), PowerState::Running | PowerState::Stopped) }

    fn power(&self) -> PowerState {
        match self.state.as_deref() {
            Some("initial" | "creating" | "starting" | "recreating" | "restoring" | "unsuspending") => PowerState::Starting,
            Some("running") => PowerState::Running,
            Some("stopping" | "suspending" | "stopping_recovery") => PowerState::Stopping,
            Some("stopped") => PowerState::Stopped,
            Some("suspended") => PowerState::Suspended,
            Some("destroying") => PowerState::Deleting,
            _ => PowerState::Unknown,
        }
    }

    fn describe(self) -> Observation<Instance> {
        let boot = MachineDisk { id: None, interface: None, retention: DiskRetention::Delete, boot: true };
        let (id, owner, power) = (self.id.to_string(), self.owner(), self.power());
        let ready = matches!(power, PowerState::Running | PowerState::Stopped);
        let observed = Instance { size: self.plan.unwrap_or_default(), hardware: Hardware::default(), power, disks: vec![boot], interfaces: Vec::new() };
        Observation::new(id.clone(), id, owner, ready, observed)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Address {
    address: Option<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Action {
    pub id: NonZero<u64>,
    pub name: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OngoingAction {
    #[serde(rename = "data")]
    pub action: Option<RunningAction>,
    pub actions_lock: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunningAction {
    pub name: Option<String>,
    pub action: Option<String>,
    #[serde(rename = "time")]
    pub estimated_seconds: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    pub id: NonZero<u64>,
    pub restore_time: Option<u64>,
    pub created_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Serialize)]
pub struct Upgrade<'input> {
    #[serde(rename = "item_price_id")]
    pub price: &'input str,
    #[serde(rename = "payment_method_id", skip_serializing_if = "Option::is_none")]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn receipt(owner: Uuid, server: Option<NonZero<u64>>, purchase: Purchase) -> Receipt {
    let id = server.map(|id| id.to_string());
    let order = purchase.order.as_ref().and_then(|order| order.id).map_or_else(|| owner.to_string(), |order| order.to_string());
    let awaiting = (purchase.awaits_payment && !purchase.setup_started).then(|| format!("Hostinger order {order} is awaiting payment or VPS assignment"));
    Receipt { id: id.clone(), immutable: id, owner, operation: Some(PendingOrder::Purchase(purchase).into()), awaiting }
}

fn refused(resource: impl core::fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }

fn numeric(id: &str) -> Result<NonZero<u64>, ProviderError> { id.parse().map_err(ProviderError::sdk(PROVIDER, "decode the VPS ID")) }
