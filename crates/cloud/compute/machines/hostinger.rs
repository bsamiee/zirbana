use core::future::ready;
use core::net::IpAddr;
use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::MIB;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::hostinger::{Client, cents};
use zirbana_accounts::http::stated;
use zirbana_accounts::rest::{Kind, Rest};
use zirbana_accounts::{Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Change, Machine, MachineDisk, Power, PowerState, Request};
use crate::hardware::Hardware;
use crate::offers::hostinger::{Plan, plans, price};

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

#[derive(Debug, Clone)]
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
    Purchase { order: Option<NonZero<u64>>, subscription: Option<String>, setup: Value },
    Ending { machine: String, subscription: String },
}

impl From<Receipt> for Operation {
    fn from(receipt: Receipt) -> Self { Self::new(PROVIDER, json!(receipt)) }
}

// --- [ANSWERS]

#[derive(Deserialize)]
struct Order {
    id: Option<NonZero<u64>>,
    subscription_id: Option<String>,
}

#[derive(Deserialize)]
struct Purchased {
    #[serde(flatten)]
    pending: Order,
    order: Option<Order>,
    virtual_machine: Option<VirtualMachine>,
}

#[derive(Deserialize)]
struct VirtualMachine {
    id: NonZero<u64>,
    state: Option<String>,
    plan: Option<String>,
    hostname: Option<String>,
    subscription_id: Option<String>,
    cpus: Option<u32>,
    memory: Option<u64>,
    data_center_id: Option<NonZero<u64>>,
    ipv4: Option<Vec<Address>>,
    ipv6: Option<Vec<Address>>,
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
    pub size: Option<u64>,
    pub restore_time: Option<u64>,
    pub created_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UpgradeEstimate {
    pub currency: String,
    #[serde(deserialize_with = "cents")]
    pub total: Option<Decimal>,
    #[serde(deserialize_with = "cents")]
    pub credits_applied: Option<Decimal>,
    #[serde(deserialize_with = "cents")]
    pub amount_due: Option<Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    #[must_use]
    pub fn new(client: Client, data_center: Option<NonZero<u64>>) -> Self { Self { client, location: Location { region: data_center.map(|id| id.to_string()), zone: None }, plans: Arc::default() } }

    // --- [CONTENT]

    pub async fn rebuild(&self, machine: &Observation<Machine>, launch: &Launch, public_key: &str) -> Result<Operation, ProviderError> {
        self.act(machine, "recreate", &json!({ "template_id": launch.template, "post_install_script_id": launch.post_install_script, "ssh_keys": [public_key] })).await
    }

    pub async fn snapshot(&self, machine: &Observation<Machine>) -> Result<Operation, ProviderError> { self.act(machine, "snapshot", &Value::Null).await }

    pub async fn restore_snapshot(&self, machine: &Observation<Machine>) -> Result<Operation, ProviderError> { self.act(machine, "snapshot/restore", &Value::Null).await }

    pub async fn backups(&self, machine: &Observation<Machine>) -> Result<Vec<Backup>, ProviderError> {
        #[derive(Deserialize)]
        struct Page {
            data: Vec<Backup>,
        }

        self.client.get::<Page>(SERVERS.into_iter().chain([machine.identity.id.as_str(), "backups"]), &[]).await.map(|page| page.data)
    }

    pub async fn restore_backup(&self, machine: &Observation<Machine>, backup: NonZero<u64>) -> Result<Operation, ProviderError> {
        self.act(machine, &format!("backups/{backup}/restore"), &Value::Null).await
    }

    // --- [SUBSCRIPTIONS]

    pub async fn estimate_upgrade(&self, subscription: &str, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        self.client.write(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade", "estimate"], &json!({ "item_price_id": price })).await
    }

    pub async fn upgrade(&self, subscription: &str, price: &str, payment_method: Option<NonZero<u64>>) -> Result<(), ProviderError> {
        let body = stated(json!({ "item_price_id": price, "payment_method_id": payment_method }));
        self.client.submit(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade"], Some(&body)).await
    }

    pub async fn set_renewal(&self, subscription: &str, renews: bool) -> Result<(), ProviderError> {
        let (method, state) = if renews { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        self.client.submit(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", state], None::<&Value>).await
    }

    // --- [MACHINES]

    async fn server<T: DeserializeOwned>(&self, id: &str) -> Result<Option<T>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn act(&self, machine: &Observation<Machine>, action: &str, body: &Value) -> Result<Operation, ProviderError> {
        let id = machine.identity.id.as_str();
        let started: Action = self.client.write(Method::POST, SERVERS.into_iter().chain([id]).chain(action.split('/')), body).await?;
        Ok(Receipt::Action { machine: id.to_owned(), action: started.id }.into())
    }

    async fn follow_purchase(&self, order: Option<NonZero<u64>>, subscription: Option<&str>, setup: &Value) -> Result<Progress, ProviderError> {
        let hostname = setup.get("hostname").and_then(Value::as_str);
        let ordered = |server: &VirtualMachine| subscription.is_some() && server.subscription_id.as_deref() == subscription || server.hostname.as_deref() == hostname;
        let order = order.map_or_else(|| "the order".to_owned(), |order| format!("order {order}"));
        let Some(server) = PROVIDER.unique(&order, self.client.get::<Vec<VirtualMachine>>(SERVERS, &[]).await?.into_iter().filter(ordered))? else {
            return Ok(Progress::Awaiting(format!("Hostinger {order} awaits payment or the assignment of its VPS")));
        };
        match server.state.as_deref() {
            Some("error") => Ok(Progress::Failed { reason: format!("setting up VPS {} failed", server.id) }),
            Some("running" | "stopped") if server.hostname.as_deref() == hostname => Ok(Progress::Finished),
            Some("initial") if server.hostname.as_deref() != hostname => {
                let subscriptions = self.client.subscriptions().await?;
                let is_paid = subscriptions.iter().any(|paid| Some(paid.id.as_str()) == subscription && paid.status.as_deref().is_some_and(|state| state.eq_ignore_ascii_case("active")));
                if is_paid {
                    let id = server.id.to_string();
                    self.client.submit(Method::POST, SERVERS.into_iter().chain([id.as_str(), "setup"]), Some(setup)).await?;
                    Ok(Progress::Pending { after: None })
                } else {
                    Ok(Progress::Awaiting(format!("Hostinger {order} awaits payment")))
                }
            }
            _ => Ok(Progress::Pending { after: None }),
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
            Receipt::Purchase { order, subscription, setup } => self.follow_purchase(order, subscription.as_deref(), &setup).await,
            Receipt::Ending { machine, subscription } => Ok(match self.server::<IgnoredAny>(&machine).await? {
                Some(_) => Progress::Awaiting(format!("VPS {machine} ends with subscription {subscription}, which no longer renews")),
                None => Progress::Finished,
            }),
            Receipt::Action { machine, action } => {
                let found = self.client.find::<Action>(SERVERS.into_iter().chain([machine.as_str(), "actions", &action.to_string()])).await?;
                Ok(match found.map(|found| found.state.unwrap_or_default()) {
                    None => Progress::Expired,
                    Some(state) if state == "success" => Progress::Finished,
                    Some(state) if matches!(state.as_str(), "error" | "cancelled") => Progress::Failed { reason: format!("action {action} on VPS {machine} is {state}") },
                    Some(_) => Progress::Pending { after: None },
                })
            }
        }
    }
}

#[async_trait]
impl Rest for Account {
    type Endpoint = ();
    type Native = Value;

    fn rows(&self, (): ()) -> BoxStream<'_, Result<(String, Value), ProviderError>> {
        let listed = async move { self.client.get::<Vec<Value>>(SERVERS, &[]).await }.into_stream().map_ok(|servers| stream::iter(servers.into_iter().map(Ok))).try_flatten();
        listed.and_then(|server| ready(PROVIDER.decode::<VirtualMachine>(&server).map(|held| (held.id.to_string(), server)))).boxed()
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<Value>, ProviderError> { self.server(id).await }

    async fn erase(&self, (): (), id: &str, _: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(server) = self.server::<VirtualMachine>(id).await? else { return Ok(None) };
        let subscription = server.subscription_id.ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("VPS {id}")))?;
        self.set_renewal(&subscription, false).await?;
        Ok(Some(Receipt::Ending { machine: id.to_owned(), subscription }.into()))
    }
}

#[async_trait]
impl Kind<Account> for Machine {
    const ENDPOINT: () = ();
    const REPLAY: Replay = Replay::Mark;
    const MARKS: bool = false;

    async fn observe(account: &Account, id: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let server = PROVIDER.decode::<VirtualMachine>(native)?;
        let state = server.state.unwrap_or_default();
        let power = match state.as_str() {
            "initial" | "creating" | "starting" | "recreating" | "restoring" | "unsuspending" => PowerState::Starting,
            "running" => PowerState::Running,
            "stopping" | "suspending" | "stopping_recovery" => PowerState::Stopping,
            "stopped" => PowerState::Stopped,
            "suspended" => PowerState::Suspended,
            "destroying" => PowerState::Deleting,
            "destroyed" => PowerState::Deleted,
            _ => PowerState::Unknown,
        };
        let catalog = account.plans.get_or_try_init(async || plans(&account.client).await).await?;
        let plan = server.plan.unwrap_or_default();
        let listed = catalog.iter().filter(|listed| [&listed.id, &listed.name].into_iter().any(|text| text.as_deref() == Some(plan.as_str()))).filter_map(|listed| listed.id.clone());
        let size = PROVIDER.unique(&plan, listed.unique())?.unwrap_or(plan);
        let observed = Self {
            state,
            power,
            size,
            hardware: Hardware {
                vcpus: server.cpus.filter(|&cpus| cpus > 0),
                memory_bytes: server.memory.filter(|&memory| memory > 0).and_then(|memory| memory.checked_mul(MIB)),
                ..Hardware::default()
            },
            disks: vec![MachineDisk::ephemeral()],
            interfaces: Vec::new(),
            public: server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect(),
            private: Vec::new(),
        };
        let owner = server.hostname.as_ref().and_then(|name| Owner::named("vm", &name.to_ascii_lowercase()));
        let location = Location { region: server.data_center_id.map(|center| center.to_string()), zone: None };
        Ok(Some(Observation { name: server.hostname, location, ..Observation::new(id.clone(), id, owner, power.is_settled(), observed) }))
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let plan = request.size.name(PROVIDER)?;
        let is_plain = request.network.is_none() && request.boot == super::BootDisk::default();
        is_plain.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the plan fixes a VPS's network and disk")))?;
        let data_center = account.location.region.as_ref().and_then(|center| center.parse::<NonZero<u64>>().ok()).ok_or_else(|| PROVIDER.refuse(plan, "a VPS order needs a data center"))?;
        price(&account.client, plan, &launch.price).await?;
        let setup = stated(json!({
            "template_id": launch.template,
            "data_center_id": data_center,
            "hostname": Lookup::Owner(owner).name("vm"),
            "ssh_keys": [request.public_key],
            "post_install_script_id": launch.post_install_script,
        }));
        let body = stated(json!({ "item_id": launch.price, "setup": setup, "payment_method_id": launch.payment_method }));
        let Purchased { pending, order, virtual_machine } = account.client.write(Method::POST, SERVERS, &body).await?;
        let Order { id: order, subscription_id: subscription } = order.unwrap_or(pending);
        (order.is_some() || subscription.is_some() || virtual_machine.is_some()).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the VPS order").unconfirmed())?;
        Ok(Submission { id: virtual_machine.map(|server| server.id.to_string()), operation: Some(Receipt::Purchase { order, subscription, setup }.into()) })
    }

    async fn apply(account: &Account, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let action = match change {
            Change::Power(Power::On) => "start",
            Change::Power(Power::Off) => "stop",
            Change::Power(Power::Cut) => return Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("Hostinger stops a VPS only gracefully"))),
            Change::Resize(_) => return Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("changing its size is an upgrade of its subscription"))),
            Change::Retain(_) => return Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("a VPS's disk goes with it"))),
        };
        account.act(found, action, &Value::Null).await.map(Some)
    }
}
