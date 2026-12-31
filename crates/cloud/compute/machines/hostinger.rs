use core::{net::IpAddr, num::NonZero};
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::hostinger::{Client, Subscription};
use zirbana_accounts::{
    Condition, Guarantees, Idempotency, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Refusal, Scope, Submission, http::omit_nulls,
};

use self::orders::{Order, Purchased, Setup};
use self::plans::{Plan, plans};
use super::{Change, DiskRetention, Lifecycle, Machine, MachineDisk, Power, PowerState, Request};
use crate::hardware::Hardware;

// --- [MODULES] -------------------------------------------------------------------------

mod orders;
pub(crate) mod plans;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Hostinger;

const SERVERS: [&str; 3] = ["vps", "v1", "virtual-machines"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, Deserialize)]
pub struct VirtualMachine {
    id: NonZero<u64>,
    state: State,
    actions_lock: Option<ActionsLock>,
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
    fn owner(&self) -> Option<Owner> { Owner::named("vm", self.hostname.as_ref()?.to_ascii_lowercase().split('.').next()?) }

    fn location(&self) -> Location { Location { region: self.data_center_id.map(|center| center.to_string()), zone: None } }

    fn is_named(&self, hostname: &str) -> bool { self.hostname.as_ref().is_some_and(|current| current.eq_ignore_ascii_case(hostname)) }

    fn is_locked(&self) -> bool { self.actions_lock == Some(ActionsLock::Locked) }

    fn condition(&self) -> Condition {
        match &self.state {
            State::Error => Condition::Failed(format!("VPS {} is in state error. Finish its setup or restore it in hPanel", self.id)),
            State::Suspended => Condition::Failed(format!("Hostinger suspended VPS {} after an abuse report. Its support alone lifts that", self.id)),
            _ if self.is_locked() => Condition::Pending,
            state => state.power().into(),
        }
    }

    fn subscription(&self) -> Result<&str, ProviderError> { self.subscription_id.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("VPS {}", self.id))) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "snake_case")]
#[display(rename_all = "snake_case")]
enum State {
    Creating,
    Destroyed,
    Destroying,
    Error,
    Initial,
    Recovery,
    Recreating,
    Restoring,
    Running,
    Starting,
    Stopped,
    Stopping,
    StoppingRecovery,
    Suspended,
    Suspending,
    Unsuspending,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

impl State {
    const fn power(&self) -> PowerState {
        match self {
            Self::Initial | Self::Creating | Self::Starting | Self::Recreating | Self::Restoring | Self::Unsuspending => PowerState::Starting,
            Self::Running => PowerState::Running,
            Self::Stopping | Self::Suspending | Self::StoppingRecovery => PowerState::Stopping,
            Self::Stopped => PowerState::Stopped,
            Self::Destroying => PowerState::Deleting,
            Self::Destroyed => PowerState::Deleted,
            Self::Error | Self::Suspended | Self::Recovery | Self::Other(_) => PowerState::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ActionsLock {
    Locked,
    #[serde(other)]
    Unlocked,
}

#[derive(Debug, Clone, Deserialize)]
struct Address {
    address: Option<IpAddr>,
}

#[derive(Debug, Default)]
pub struct Plans(Option<Result<Arc<[Plan]>, ProviderError>>);

// --- [ACTIONS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Receipt {
    Action { machine: String, action: NonZero<u64>, hostname: Option<String> },
    Delivery { order: Option<Order>, machine: Option<NonZero<u64>>, setup: Setup },
    Upgrade { order: Order, machine: String, from: Option<String> },
    Ending { machine: String, subscription: String },
}

impl From<Receipt> for Operation {
    fn from(receipt: Receipt) -> Self { Self::new(json!(receipt)) }
}

#[derive(Deserialize)]
struct Action {
    id: NonZero<u64>,
    state: String,
}

#[derive(Deserialize)]
struct OngoingAction {
    data: Option<RunningAction>,
    actions_lock: ActionsLock,
}

#[derive(Deserialize)]
struct RunningAction {
    name: String,
}

// --- [RESTORE_POINTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum RestorePoint {
    #[display("snapshot")]
    Snapshot,
    #[display("backups/{_0}")]
    Backup(NonZero<u64>),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Snapshot {
    pub id: NonZero<u64>,
    #[serde(rename(deserialize = "restore_time"))]
    pub restore_seconds: Option<u64>,
    pub created_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Backup {
    pub id: NonZero<u64>,
    pub location: Option<String>,
    #[serde(rename(deserialize = "size"))]
    pub kilobytes: Option<u64>,
    #[serde(rename(deserialize = "restore_time"))]
    pub restore_seconds: Option<u64>,
    pub created_at: Option<Timestamp>,
}

// --- [ACCOUNTS]

#[derive(Debug, Clone)]
pub struct Account {
    pub client: Client,
    location: Location,
}

impl Account {
    pub fn new(client: Client, data_center: Option<NonZero<u64>>) -> Self { Self { client, location: Location { region: data_center.map(|id| id.to_string()), zone: None } } }

    async fn server(&self, id: &str) -> Result<Option<VirtualMachine>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn act(&self, server: &Observation<Machine>, method: Method, action: &str, body: Value) -> Result<Operation, ProviderError> {
        let machine = &server.identity.id;
        match self.client.write::<Action>(method, path(machine, action), &omit_nulls(body)).await {
            Ok(Action { id, .. }) => Ok(Receipt::Action { machine: machine.clone(), action: id, hostname: server.name.clone() }.into()),
            Err(error) if error.status().is_some_and(|status| status.is_client_error()) => {
                let ongoing = self.client.get::<OngoingAction>(path(machine, "ongoing-action"), &[]).await;
                let holder = match ongoing {
                    Ok(OngoingAction { data: Some(RunningAction { name }), .. }) => format!("VPS {machine}, on which the action {name} runs"),
                    Ok(OngoingAction { data: None, actions_lock: ActionsLock::Locked }) => format!("VPS {machine}, which is locked"),
                    Ok(OngoingAction { data: None, actions_lock: ActionsLock::Unlocked }) | Err(_) => return Err(error),
                };
                Err(PROVIDER.refuse(holder, Refusal::State("Hostinger changes it once its present action ends")))
            }
            Err(error) => Err(error),
        }
    }

    // --- [SYSTEMS]

    pub async fn rebuild(&self, machine: &Observation<Machine>, template: NonZero<u64>, post_install_script: Option<NonZero<u64>>, public_key: &str) -> Result<Operation, ProviderError> {
        self.act(machine, Method::POST, "recreate", json!({ "template_id": template, "post_install_script_id": post_install_script, "ssh_keys": [public_key] })).await
    }

    pub async fn snapshot(&self, machine: &Observation<Machine>) -> Result<Option<Snapshot>, ProviderError> { self.client.find(path(&machine.identity.id, "snapshot")).await }

    pub async fn take_snapshot(&self, machine: &Observation<Machine>, replaced: Option<NonZero<u64>>) -> Result<Operation, ProviderError> {
        let is_free = self.snapshot(machine).await?.is_none_or(|snapshot| Some(snapshot.id) == replaced);
        is_free.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::State("a VPS keeps one snapshot. Name the one it holds to replace it")))?;
        self.act(machine, Method::POST, "snapshot", json!({})).await
    }

    pub async fn backups(&self, machine: &Observation<Machine>) -> Result<Vec<Backup>, ProviderError> { self.client.list(path(&machine.identity.id, "backups"), []).await }

    pub async fn restore(&self, machine: &Observation<Machine>, point: RestorePoint) -> Result<Operation, ProviderError> {
        self.act(machine, Method::POST, &format!("{point}/restore"), json!({})).await
    }

    pub async fn discard(&self, machine: &Observation<Machine>, point: RestorePoint) -> Result<Operation, ProviderError> { self.act(machine, Method::DELETE, &point.to_string(), json!({})).await }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> {
        match PROVIDER.decode(receipt)? {
            Receipt::Action { machine, action, hostname } => {
                let Some(Action { state, .. }) = self.client.find(path(&machine, &format!("actions/{action}"))).await? else { return Ok(Progress::Expired) };
                match state.as_str() {
                    "success" if hostname.is_none() => Ok(Progress::Finished),
                    "success" => self.advance(self.server(&machine).await?, hostname.as_deref(), None).await,
                    "error" | "cancelled" => Ok(Progress::Failed { reason: format!("action {action} on VPS {machine} ended with {state}") }),
                    "created" | "delayed" | "sent" | "started" => Ok(Progress::Pending { after: None }),
                    _ => Ok(Progress::unrecognized(PROVIDER, format_args!("action {action} on VPS {machine}"), state)),
                }
            }
            Receipt::Delivery { order, machine, setup } => self.deliver(order.as_ref(), machine, &setup).await,
            Receipt::Upgrade { order, machine, from } => match self.server(&machine).await? {
                Some(server) if server.plan == from => Ok(order.payment(&format!("VPS {machine} keeps its plan until then"))),
                server => self.advance(server, None, None).await,
            },
            Receipt::Ending { machine, subscription } => Ok(match self.server(&machine).await?.map(|server| server.state.power()) {
                None | Some(PowerState::Deleted) => Progress::Finished,
                Some(_) => match self.client.subscription(&subscription).await? {
                    Some(Subscription { is_auto_renewed: Some(true), .. }) => Progress::Failed { reason: format!("VPS {machine} stays, as subscription {subscription} still renews") },
                    Some(_) | None => Progress::Ending,
                },
            }),
        }
    }
}

#[async_trait]
impl Natives<VirtualMachine> for Account {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<VirtualMachine, ProviderError>> { self.client.rows(SERVERS, []) }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<VirtualMachine>, ProviderError> { self.server(id).await }

    async fn erase<T: Sync>(&self, (): (), machine: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> {
        let Some(server) = self.server(&machine.identity.id).await? else { return Ok(Operation::default()) };
        self.end_renewal(server.subscription()?, Some(&machine.identity)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Machine {
    type Native = VirtualMachine;
    type Related = Plans;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::None };

    async fn related(account: &Account, _: &[VirtualMachine]) -> Result<Plans, ProviderError> { Ok(Plans(Some(plans(&account.client).await))) }

    fn observe(_: &Account, server: VirtualMachine, Plans(listed): &Plans) -> Result<Observation<Self>, ProviderError> {
        let (id, owner, location, condition) = (server.id.to_string(), server.owner(), server.location(), server.condition());
        let plans = listed.as_ref().map(Result::as_ref);
        let size = plans.and_then(Result::ok).and_then(|plans| {
            let sold = plans.iter().filter(|plan| server.plan.as_deref().is_some_and(|name| plan.is_named(name)));
            sold.filter_map(|plan| plan.id.clone()).unique().exactly_one().ok().or_else(|| server.plan.clone())
        });
        let unread = plans.and_then(Result::err).map_or_default(Hardware::unknown);
        let machine = Self {
            state: server.state.to_string(),
            power: server.state.power(),
            lifecycle: Lifecycle::Prepaid,
            size,
            hardware: Hardware { warning: unread.warning, ..Hardware::sized(server.cpus, server.memory) },
            disks: vec![MachineDisk { retention: DiskRetention::Delete, boot: true, .. }],
            public: server.ipv4.into_iter().chain(server.ipv6).flatten().filter_map(|interface| interface.address).unique().collect(),
            ..
        };
        Ok(Observation { name: server.hostname, location, ..Observation::new(id.clone(), id, owner, condition, machine) })
    }

    fn check(account: &Account, request: &Request<'_>) -> Result<(), ProviderError> { Setup::new(account, request, Owner::NOBODY).and(request.size.name(PROVIDER)).map(drop) }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (launch, setup) = (request.launch::<Launch>(PROVIDER)?, Setup::new(account, &request, owner)?);
        account.quote(request.size.name(PROVIDER)?, &launch.price).await?;
        let body = omit_nulls(json!({ "item_id": launch.price, "setup": setup, "payment_method_id": launch.payment_method }));
        let (order, machine) = match account.client.write(Method::POST, SERVERS, &body).await? {
            Purchased::Ordered { order, virtual_machine } => (order, virtual_machine.map(|assigned| assigned.id)),
            Purchased::Paying(order) => (order, None),
        };
        Ok(Submission { id: machine.map(|id| id.to_string()), operation: Receipt::Delivery { order: Some(order.accepted()?), machine, setup }.into() })
    }

    async fn apply(account: &Account, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let action = match change {
            Change::Power(Power::On) => Ok("start"),
            Change::Power(Power::Off | Power::Cut) => Ok("stop"),
            Change::Resize(_) => Err("a larger plan is bought and none is smaller. Estimate the upgrade of its subscription, then order it"),
            Change::Retain(_) => Err("a VPS's disk goes with it"),
        };
        let action = action.map_err(|reason| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported(reason)))?;
        account.act(machine, Method::POST, action, json!({})).await
    }
}

fn path<'path>(machine: &'path str, rest: &'path str) -> impl Iterator<Item = &'path str> { SERVERS.into_iter().chain([machine]).chain(rest.split('/')) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::orders::{Launch, UpgradeEstimate};
