use core::{future::ready, net::IpAddr, num::NonZero};
use std::{error::Report, sync::Arc};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::hostinger::Client;
use zirbana_accounts::http::omit_nulls;
use zirbana_accounts::{
    Discovery, Guarantees, Idempotency, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Ownership, Progress, Provider, ProviderError, Refusal, Scope, Submission, observed_with,
};

use self::orders::Purchase;
use self::plans::{Plan, plans};
use self::subscriptions::{Ending, Upgrade};
use super::{Change, DiskRetention, Lifecycle, Machine, MachineDisk, Power, PowerState, Request};
use crate::hardware::Hardware;
use crate::health::Monitor;
use crate::logins::Logins;

// --- [MODULES] -------------------------------------------------------------------------

mod backups;
mod orders;
pub(crate) mod plans;
mod subscriptions;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Hostinger;

const SERVERS: [&str; 3] = ["vps", "v1", "virtual-machines"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Deserialize)]
struct VirtualMachine {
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

    fn is_named(&self, hostname: &str) -> bool { self.hostname.as_ref().is_some_and(|current| current.eq_ignore_ascii_case(hostname)) }

    fn is_unclaimed(&self) -> bool { self.owner().is_none() && matches!(self.state, State::Initial | State::Creating | State::Error) }

    const fn is_locked(&self) -> bool { matches!(self.actions_lock, Some(ActionsLock::Locked)) }

    const fn is_ready(&self) -> bool { self.state.power().is_settled() && !self.is_locked() }

    fn identified(&self) -> Observation<()> {
        let id = self.id.to_string();
        let location = Location { region: self.data_center_id.map(|center| center.to_string()), zone: None };
        Observation { name: self.hostname.clone(), location, ..Observation::new(id.clone(), id, self.owner(), self.is_ready(), ()) }
    }

    fn subscription(&self) -> Result<&str, ProviderError> { self.subscription_id.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("VPS {}", self.id))) }

    fn observed(self, catalog: Result<&[Plan], String>) -> Observation<Machine> {
        let (identified, power) = (self.identified(), self.state.power());
        let failure = self.state.remedy().map(|remedy| format!("VPS {} is in state {}. {remedy}", self.id, self.state));
        let item = |plans: &[Plan]| {
            let sold = plans.iter().filter(|plan| self.plan.as_deref().is_some_and(|name| plan.is_named(name)));
            sold.filter_map(|plan| plan.id.clone()).unique().exactly_one().ok().or_else(|| self.plan.clone())
        };
        let (size, warning) = catalog.map_or_else(|unread| (None, Some(unread)), |plans| (item(plans), None));
        let machine = Machine {
            state: self.state.to_string(),
            power,
            lifecycle: Lifecycle::Prepaid,
            size,
            hardware: Hardware { warning, ..Hardware::sized(self.cpus, self.memory) },
            disks: vec![MachineDisk { retention: DiskRetention::Delete, boot: true, .. }],
            public: self.ipv4.into_iter().chain(self.ipv6).flatten().filter_map(|interface| interface.address).unique().collect(),
            ..
        };
        Observation { failure, ..identified.map(|()| machine) }
    }
}

#[derive(Deserialize, derive_more::Display)]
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

    const fn remedy(&self) -> Option<&'static str> {
        match self {
            Self::Error => Some("Finish its setup or restore it in hPanel"),
            Self::Suspended => Some("Hostinger blocks it after an abuse report. Its support alone lifts that"),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ActionsLock {
    Locked,
    #[serde(other)]
    Unlocked,
}

#[derive(Deserialize)]
struct Address {
    address: Option<IpAddr>,
}

// --- [ACTIONS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Receipt {
    Action { machine: String, action: NonZero<u64>, hostname: Option<String> },
    Purchase(Purchase),
    Upgrade(Upgrade),
    Ending(Ending),
}

impl From<Receipt> for Operation {
    fn from(receipt: Receipt) -> Self { Self::new(PROVIDER, json!(receipt)) }
}

#[derive(Deserialize)]
struct Action {
    id: NonZero<u64>,
    state: ActionState,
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

#[derive(Deserialize, derive_more::Display)]
#[serde(rename_all = "snake_case")]
#[display(rename_all = "snake_case")]
enum ActionState {
    Cancelled,
    Created,
    Delayed,
    Error,
    Sent,
    Started,
    Success,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

// --- [ACCOUNTS]

#[derive(Debug, Clone)]
pub struct Account {
    pub client: Client,
    location: Location,
}

impl Account {
    #[must_use]
    pub fn new(client: Client, data_center: Option<NonZero<u64>>) -> Self { Self { client, location: Location { region: data_center.map(|id| id.to_string()), zone: None } } }

    pub async fn rebuild(&self, machine: &Observation<Machine>, template: NonZero<u64>, post_install_script: Option<NonZero<u64>>, public_key: &str) -> Result<Operation, ProviderError> {
        let body = omit_nulls(json!({ "template_id": template, "post_install_script_id": post_install_script, "ssh_keys": [public_key] }));
        self.act(machine, Method::POST, "recreate", &body, machine.name.clone()).await
    }

    async fn servers(&self) -> Result<Vec<VirtualMachine>, ProviderError> { self.client.get(SERVERS, &[]).await }

    async fn server(&self, id: &str) -> Result<Option<VirtualMachine>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn current(&self, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
        let current = self.server(&machine.identity.id).await?.map(|server| server.identified().map(|()| server));
        machine.confirm(PROVIDER, current).map(|current| current.observed)
    }

    async fn rename(&self, server: &VirtualMachine, hostname: &str) -> Result<Progress, ProviderError> {
        match (server.is_ready(), server.is_named(hostname)) {
            (true, true) => Ok(Progress::Finished),
            (true, false) => self.client.submit(Method::PUT, path(&server.id.to_string(), "hostname"), Some(&json!({ "hostname": hostname }))).await.map(|()| Progress::Pending { after: None }),
            (false, _) => Ok(Progress::Pending { after: None }),
        }
    }

    async fn submit(&self, machine: &Observation<Machine>, method: Method, action: &str) -> Result<Operation, ProviderError> { self.act(machine, method, action, &json!({}), None).await }

    async fn act(&self, machine: &Observation<Machine>, method: Method, action: &str, body: &Value, hostname: Option<String>) -> Result<Operation, ProviderError> {
        let machine = &machine.identity.id;
        match self.client.write::<Action>(method, path(machine, action), body).await {
            Ok(Action { id, .. }) => Ok(Receipt::Action { machine: machine.clone(), action: id, hostname }.into()),
            Err(error) if error.status().is_some_and(|status| status.is_client_error()) => Err(self.occupied(machine).await.unwrap_or(error)),
            Err(error) => Err(error),
        }
    }

    async fn occupied(&self, machine: &str) -> Option<ProviderError> {
        let OngoingAction { data, actions_lock } = self.client.get(path(machine, "ongoing-action"), &[]).await.ok()?;
        let resource = match (data, actions_lock) {
            (Some(RunningAction { name }), _) => Some(format!("VPS {machine}, on which the action {name} runs")),
            (None, ActionsLock::Locked) => Some(format!("VPS {machine}, which is locked")),
            (None, ActionsLock::Unlocked) => None,
        }?;
        Some(PROVIDER.refuse(resource, Refusal::State("Hostinger changes it once its present action ends")))
    }

    async fn follow(&self, machine: &str, action: NonZero<u64>, hostname: Option<&str>) -> Result<Progress, ProviderError> {
        let Some(Action { state, .. }) = self.client.find(path(machine, &format!("actions/{action}"))).await? else { return Ok(Progress::Expired) };
        match (state, hostname) {
            (ActionState::Success, None) => Ok(Progress::Finished),
            (ActionState::Success, Some(hostname)) => match self.server(machine).await? {
                None => Ok(gone(machine)),
                Some(server) => self.rename(&server, hostname).await,
            },
            (state @ (ActionState::Error | ActionState::Cancelled), _) => Ok(Progress::Failed { reason: format!("action {action} on VPS {machine} ended with {state}") }),
            (ActionState::Created | ActionState::Delayed | ActionState::Sent | ActionState::Started, _) => Ok(Progress::Pending { after: None }),
            (ActionState::Other(state), _) => Ok(Progress::unrecognized(PROVIDER, format_args!("action {action} on VPS {machine}"), state)),
        }
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn progress(&self, receipt: &zirbana_accounts::OperationReceipt) -> Result<Progress, ProviderError> {
        match receipt.decode(PROVIDER)? {
            Receipt::Action { machine, action, hostname } => self.follow(&machine, action, hostname.as_deref()).await,
            Receipt::Purchase(purchase) => purchase.advance(self).await,
            Receipt::Upgrade(upgrade) => upgrade.progress(self).await,
            Receipt::Ending(ending) => ending.progress(self).await,
        }
    }
}

#[async_trait]
impl Natives<Value> for Account {
    type Endpoint = ();

    fn rows(&self, (): (), lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Value, ProviderError>> {
        let owner = lookup.and_then(|lookup| if let Lookup::Owner(owner) = lookup { Some(Owner::Request(owner)) } else { None });
        let servers = stream::once(self.client.get::<Vec<Value>>(SERVERS, &[])).map_ok(|servers| stream::iter(servers).map(Ok)).try_flatten();
        let matching = move |native: Value| Ok((owner.is_none() || PROVIDER.decode::<VirtualMachine>(&native)?.owner() == owner).then_some(native));
        servers.try_filter_map(move |native| ready(matching(native))).boxed()
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<Value>, ProviderError> { self.client.find(SERVERS.into_iter().chain([id])).await }

    async fn erase<T: Sync>(&self, (): (), machine: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(server) = self.server(&machine.identity.id).await? else { return Ok(None) };
        self.end_renewal(server.subscription()?, Some(&machine.identity)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Machine {
    type Native = Value;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::None };

    async fn observe(account: &Account, native: Value) -> Result<Observation<Self>, ProviderError> {
        let server = PROVIDER.decode::<VirtualMachine>(native)?;
        Ok(server.observed(plans(&account.client).await.as_deref().map_err(|unread| Report::new(unread).to_string())))
    }

    fn discover<'scope>(account: &'scope Account, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        let servers = Self::rows(account, lookup);
        match lookup {
            Some(_) => zirbana_accounts::observed(account.limits(), servers, |native| <Self as Kind<Account>>::observe(account, native)),
            None => observed_with(
                account.limits(),
                servers,
                |_| catalog(account),
                |native, plans| {
                    let catalog = plans.as_ref().map(|plans| &***plans).ok_or_else(|| "the VPS catalog was not read".to_owned());
                    ready(PROVIDER.decode::<VirtualMachine>(native).map(|server| server.observed(catalog)))
                },
            ),
        }
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { account.purchase(&request, owner).await }

    async fn apply(account: &Account, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let unsupported = |reason| Err(PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported(reason)));
        let action = match change {
            Change::Power(Power::On) => "start",
            Change::Power(Power::Off | Power::Cut) => "stop",
            Change::Resize(_) => return unsupported("a larger plan is bought and none is smaller. Estimate the upgrade of its subscription, then order it"),
            Change::Retain(_) => return unsupported("a VPS's disk goes with it"),
        };
        account.submit(machine, Method::POST, action).await.map(Some)
    }
}

impl Logins<Machine> for Account {}

impl Monitor<Machine> for Account {}

async fn catalog(account: &Account) -> Result<Arc<[Plan]>, ProviderError> { plans(&account.client).await.map_err(ProviderError::unread("the VPS catalog")) }

fn path<'path>(machine: &'path str, rest: &'path str) -> impl Iterator<Item = &'path str> { SERVERS.into_iter().chain([machine]).chain(rest.split('/')) }

fn gone(machine: &str) -> Progress { Progress::Failed { reason: format!("VPS {machine} no longer exists") } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::backups::{Backup, Snapshot};
pub use self::orders::Launch;
pub use self::subscriptions::UpgradeEstimate;
