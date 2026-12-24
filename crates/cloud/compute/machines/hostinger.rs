use core::net::IpAddr;
use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::MIB;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::hostinger::{Client, cents};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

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

#[derive(Debug, Clone, Deserialize)]
struct Order {
    id: Option<NonZero<u64>>,
    subscription_id: Option<String>,
}

#[derive(Deserialize)]
struct Purchased {
    order: Option<Order>,
    virtual_machine: Option<VirtualMachine>,
}

#[derive(Debug, Clone, Deserialize)]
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

impl VirtualMachine {
    fn owner(&self) -> Option<Owner> { self.hostname.as_deref()?.to_ascii_lowercase().strip_prefix("vm-")?.parse().ok().map(Owner::Request) }

    fn power(&self) -> PowerState {
        match self.state.as_deref() {
            Some("initial" | "creating" | "starting" | "recreating" | "restoring" | "unsuspending") => PowerState::Starting,
            Some("running") => PowerState::Running,
            Some("stopping" | "suspending" | "stopping_recovery") => PowerState::Stopping,
            Some("stopped") => PowerState::Stopped,
            Some("suspended") => PowerState::Suspended,
            Some("destroying") => PowerState::Deleting,
            Some("destroyed") => PowerState::Deleted,
            _ => PowerState::Unknown,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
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
        self.act(Method::POST, machine, "recreate", &json!({ "template_id": launch.template, "post_install_script_id": launch.post_install_script, "ssh_keys": [public_key] })).await
    }

    pub async fn snapshot(&self, machine: &Observation<Machine>) -> Result<Operation, ProviderError> { self.act(Method::POST, machine, "snapshot", &Value::Null).await }

    pub async fn restore_snapshot(&self, machine: &Observation<Machine>) -> Result<Operation, ProviderError> { self.act(Method::POST, machine, "snapshot/restore", &Value::Null).await }

    pub async fn backups(&self, machine: &Observation<Machine>) -> Result<Vec<Backup>, ProviderError> {
        #[derive(Deserialize)]
        struct Page {
            data: Vec<Backup>,
        }

        self.client.get::<Page>(SERVERS.into_iter().chain([machine.identity.id.as_str(), "backups"]), &[]).await.map(|page| page.data)
    }

    pub async fn restore_backup(&self, machine: &Observation<Machine>, backup: NonZero<u64>) -> Result<Operation, ProviderError> {
        self.act(Method::POST, machine, &format!("backups/{backup}/restore"), &Value::Null).await
    }

    // --- [SUBSCRIPTIONS]

    pub async fn estimate_upgrade(&self, subscription: &str, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        self.client.write(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade", "estimate"], &json!({ "item_price_id": price })).await
    }

    pub async fn upgrade(&self, subscription: &str, price: &str, payment_method: Option<NonZero<u64>>) -> Result<(), ProviderError> {
        let body = match payment_method {
            Some(method) => json!({ "item_price_id": price, "payment_method_id": method }),
            None => json!({ "item_price_id": price }),
        };
        self.client.submit(Method::POST, ["billing", "v1", "subscriptions", subscription, "upgrade"], Some(&body)).await
    }

    pub async fn set_renewal(&self, subscription: &str, renews: bool) -> Result<(), ProviderError> {
        let (method, state) = if renews { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        self.client.submit(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", state], None::<&Value>).await
    }

    // --- [MACHINES]

    async fn servers(&self) -> Result<Vec<VirtualMachine>, ProviderError> { self.client.get(SERVERS, &[]).await }

    async fn server(&self, id: &str) -> Result<Option<VirtualMachine>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn act(&self, method: Method, machine: &Observation<Machine>, action: &str, body: &Value) -> Result<Operation, ProviderError> {
        let id = machine.identity.id.as_str();
        let started: Action = self.client.write(method, SERVERS.into_iter().chain([id]).chain(action.split('/')), body).await?;
        Ok(Receipt::Action { machine: id.to_owned(), action: started.id }.into())
    }

    async fn observe(&self, server: VirtualMachine) -> Result<Observation<Machine>, ProviderError> {
        let (id, owner, power) = (server.id.to_string(), server.owner(), server.power());
        let catalog = self.plans.get_or_try_init(async || plans(&self.client).await).await?;
        let plan = server.plan.unwrap_or_default();
        let listed = catalog.iter().filter(|listed| [&listed.id, &listed.name].into_iter().any(|text| text.as_deref() == Some(plan.as_str()))).filter_map(|listed| listed.id.clone());
        let size = PROVIDER.unique(&plan, listed.unique())?.unwrap_or(plan);
        let observed = Machine {
            state: server.state.unwrap_or_default(),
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
        let location = Location { region: server.data_center_id.map(|center| center.to_string()), zone: None };
        Ok(Observation { name: server.hostname, location, ..Observation::new(id.clone(), id, owner, power.is_settled(), observed) })
    }

    async fn follow_purchase(&self, order: Option<NonZero<u64>>, subscription: Option<&str>, setup: &Value) -> Result<Progress, ProviderError> {
        let hostname = setup.get("hostname").and_then(Value::as_str);
        let ordered = |server: &VirtualMachine| subscription.is_some() && server.subscription_id.as_deref() == subscription || server.hostname.as_deref() == hostname;
        let order = order.map_or_else(|| "the order".to_owned(), |order| format!("order {order}"));
        let Some(server) = PROVIDER.unique(&order, self.servers().await?.into_iter().filter(ordered))? else {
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
            Receipt::Ending { machine, subscription } => Ok(match self.server(&machine).await? {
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
impl Supplier<Machine> for Account {
    fn list(&self) -> Discovery<'_, Machine> {
        let servers = self.servers().into_stream().map_ok(|servers| stream::iter(servers.into_iter().map(Ok))).try_flatten();
        servers.and_then(|server| self.observe(server)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Machine>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
            Lookup::Id(id) => match self.server(id).await? {
                Some(server) => self.observe(server).await.map(Some),
                None => Ok(None),
            },
        }
    }

    fn replay(&self) -> Replay { Replay::Mark }

    fn marks(&self) -> bool { false }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let plan = request.size.name(PROVIDER)?;
        let is_plain = request.network.is_none() && request.boot == super::BootDisk::default();
        is_plain.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the plan fixes a VPS's network and disk")))?;
        let data_center = self.location.region.as_ref().and_then(|center| center.parse::<NonZero<u64>>().ok()).ok_or_else(|| PROVIDER.refuse(plan, "a VPS order needs a data center"))?;
        price(&self.client, plan, &launch.price).await?;
        let mut setup = json!({ "template_id": launch.template, "data_center_id": data_center, "hostname": Lookup::Owner(owner).name("vm"), "ssh_keys": [request.public_key] });
        if let (Some(script), Some(fields)) = (launch.post_install_script, setup.as_object_mut()) {
            fields.insert("post_install_script_id".to_owned(), json!(script));
        }
        let mut body = json!({ "item_id": launch.price, "setup": setup });
        if let (Some(method), Some(fields)) = (launch.payment_method, body.as_object_mut()) {
            fields.insert("payment_method_id".to_owned(), json!(method));
        }
        let response = self.client.send(self.client.request(Method::POST, SERVERS)?.json(&body)).await.map_err(ProviderError::mutation)?;
        let answer = match response.status {
            StatusCode::ACCEPTED => response.decode().map(|order| Purchased { order: Some(order), virtual_machine: None }),
            _ => response.decode(),
        };
        let Purchased { order, virtual_machine } = answer.map_err(ProviderError::mutation)?;
        (order.is_some() || virtual_machine.is_some()).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the VPS order").unconfirmed())?;
        let (order, subscription) = order.map_or_default(|order| (order.id, order.subscription_id));
        Ok(Submission { id: virtual_machine.map(|server| server.id.to_string()), operation: Some(Receipt::Purchase { order, subscription, setup }.into()) })
    }

    async fn apply(&self, found: &Observation<Machine>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let action = match change {
            Change::Power(Power::On) => "start",
            Change::Power(Power::Off) => "stop",
            Change::Power(Power::Cut) => return Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("Hostinger stops a VPS only gracefully"))),
            Change::Resize(_) => return Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("changing its size is an upgrade of its subscription"))),
            Change::Retain(_) => return Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("a VPS's disk goes with it"))),
        };
        self.act(Method::POST, found, action, &Value::Null).await.map(Some)
    }

    async fn delete(&self, found: &Observation<Machine>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let Some(server) = self.server(id).await? else { return Ok(None) };
        let subscription = server.subscription_id.ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("VPS {id}")))?;
        self.set_renewal(&subscription, false).await?;
        Ok(Some(Receipt::Ending { machine: id.clone(), subscription }.into()))
    }
}
