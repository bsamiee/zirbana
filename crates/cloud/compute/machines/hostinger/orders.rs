use core::{cmp::Reverse, num::NonZero};
use std::collections::HashMap;

use async_trait::async_trait;
use futures::future::{OptionFuture, join3};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::hostinger::SubscriptionStatus;
use zirbana_accounts::http::omit_nulls;
use zirbana_accounts::{Observation, Operation, Owner, Progress, ProviderError, Refusal, Scope, Submission};

use super::plans::plans;
use super::{Account, PROVIDER, Receipt, SERVERS, State, VirtualMachine, path};
use crate::machines::{BootDisk, Machine, Request};
use crate::orders::{Orders, Orphan};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub price: String,
    pub template: NonZero<u64>,
    pub payment_method: Option<NonZero<u64>>,
    pub post_install_script: Option<NonZero<u64>>,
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

// --- [PURCHASES]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Order {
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
    pub(super) fn accepted(self) -> Result<Self, ProviderError> {
        match self.status {
            OrderStatus::Refused =>
                Err(PROVIDER.refuse(format_args!("order {}", self.id), "its payment was refused or returned, so it brings nothing. Settle the payment method before ordering again")),
            OrderStatus::Completed | OrderStatus::Open => Ok(self),
        }
    }

    pub(super) fn payment(&self, meanwhile: &str) -> Progress {
        match self.status {
            OrderStatus::Completed => Progress::Pending { after: None },
            OrderStatus::Open | OrderStatus::Refused => Progress::Awaiting(format!("Hostinger order {} awaits payment. {meanwhile}", self.id)),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Purchased {
    Ordered { order: Order, virtual_machine: Option<Assigned> },
    Paying(Order),
}

#[derive(Deserialize)]
struct Assigned {
    id: NonZero<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Purchase {
    origin: Origin,
    setup: Setup,
}

#[derive(Debug, Clone, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
enum Origin {
    #[display("order {}", order.id)]
    Order { order: Order, machine: Option<NonZero<u64>> },
    #[display("the purchase of VPS {_0}")]
    Chosen(NonZero<u64>),
}

impl Purchase {
    fn subscription(&self) -> Option<&str> { if let Origin::Order { order, .. } = &self.origin { order.subscription_id.as_deref() } else { None } }

    fn is_delivered_as(&self, server: &VirtualMachine) -> bool {
        match &self.origin {
            Origin::Order { machine: Some(id), .. } | Origin::Chosen(id) => server.id == *id,
            Origin::Order { order: Order { subscription_id: Some(paid), .. }, machine: None } => server.subscription_id.as_ref() == Some(paid),
            Origin::Order { order: Order { subscription_id: None, .. }, machine: None } => server.is_named(&self.setup.hostname),
        }
    }

    fn is_replaced_by(&self, server: &VirtualMachine) -> bool {
        server.data_center_id.is_some_and(|center| center != self.setup.data_center_id) || server.subscription_id.as_deref().zip(self.subscription()).is_some_and(|(current, paid)| current != paid)
    }

    pub(super) async fn advance(&self, account: &Account) -> Result<Progress, ProviderError> {
        let Self { origin, setup } = self;
        let hostname = setup.hostname.as_str();
        let delivered = account.servers().await?.into_iter().filter(|server| self.is_delivered_as(server));
        let Some(server) = PROVIDER.unique(origin, delivered)? else { return self.payment(account).await };
        match (&server.state, server.state.remedy()) {
            _ if self.is_replaced_by(&server) => Err(PROVIDER.refuse(server.id, Refusal::Replaced)),
            _ if server.owner().is_some() && !server.is_named(hostname) => Err(PROVIDER.refuse(server.id, Refusal::Foreign)),
            (state @ (State::Destroying | State::Destroyed), _) => Ok(Progress::Failed { reason: format!("VPS {} of {origin} is {state}", server.id) }),
            (state, Some(remedy)) => Ok(Progress::Awaiting(format!("VPS {} of {origin} is in state {state}. {remedy}", server.id))),
            (State::Initial, None) if !server.is_locked() && !server.is_named(hostname) => account.install(&server.id.to_string(), setup).await.map(|()| Progress::Pending { after: None }),
            _ => account.rename(&server, hostname).await,
        }
    }

    async fn payment(&self, account: &Account) -> Result<Progress, ProviderError> {
        let Self { origin, setup } = self;
        let Origin::Order { order, .. } = origin else { return Ok(Progress::Failed { reason: format!("{origin} no longer exists") }) };
        let subscription = OptionFuture::from(self.subscription().map(|id| account.client.subscription(id))).await.transpose()?.flatten();
        Ok(match subscription.and_then(|subscription| subscription.status) {
            Some(status @ (SubscriptionStatus::Cancelled | SubscriptionStatus::Transferred)) => Progress::Failed { reason: format!("the subscription of {origin} is {status}") },
            _ => order.payment(&format!("If its VPS already waits for setup in hPanel, set it up there with the hostname {}", setup.hostname)),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Orders<Machine> for Account {
    async fn orphans(&self, request: &Request<'_>) -> Result<Vec<Orphan<Machine>>, ProviderError> {
        let item = request.size.name(PROVIDER)?;
        let (plans, subscriptions, servers) = join3(plans(&self.client), self.client.subscriptions(), self.servers()).await;
        let (plans, subscriptions, servers) = (plans?, subscriptions?, servers?);
        let sold = plans
            .iter()
            .find(|plan| plan.id.as_deref() == Some(item))
            .ok_or_else(|| PROVIDER.refuse(item, Refusal::State("the VPS catalog no longer lists the plan, so its purchases are not found")))?;
        let mut delivered = servers.into_iter().filter_map(|server| Some((server.subscription_id.clone()?, server))).collect::<HashMap<_, _>>();
        let orphans = subscriptions.into_iter().filter(|subscription| !subscription.is_ending()).filter_map(|subscription| {
            let server = delivered.remove(&subscription.id);
            let plan = server.as_ref().and_then(|server| server.plan.clone()).or(subscription.name).filter(|name| sold.is_named(name))?;
            server.as_ref().is_none_or(|server| server.is_unclaimed() && self.is_here(server)).then(|| Orphan {
                subscription: subscription.id,
                object: server.map(|server| server.observed(Ok(&plans))),
                plan,
                total: subscription.total_price,
                currency: subscription.currency_code,
                bought_at: subscription.created_at,
            })
        });
        Ok(orphans.sorted_by_key(|orphan| Reverse(orphan.bought_at)).collect())
    }

    async fn complete(&self, machine: &Observation<Machine>, request: &Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = machine.identity.id.as_str();
        let server = self.current(machine).await?;
        request.size.matches(&machine.observed, PROVIDER).ok_or_else(|| PROVIDER.refuse(id, "its plan is another than the order names, or was not read"))?;
        let purchase = Purchase { origin: Origin::Chosen(server.id), setup: self.setup(request, owner)? };
        purchase.advance(self).await?;
        Ok(Submission::new(id, Operation::from(Receipt::Purchase(purchase))))
    }

    async fn cancel(&self, orphan: &Orphan<Machine>) -> Result<Option<Operation>, ProviderError> { self.end_renewal(&orphan.subscription, orphan.object.as_ref().map(|server| &server.identity)).await }
}

impl Account {
    pub(super) async fn purchase(&self, request: &Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (launch, setup) = (request.launch::<Launch>(PROVIDER)?, self.setup(request, owner)?);
        self.quote(request.size.name(PROVIDER)?, &launch.price).await?;
        let body = omit_nulls(json!({ "item_id": launch.price, "setup": setup, "payment_method_id": launch.payment_method }));
        let (order, machine) = match self.client.write(Method::POST, SERVERS, &body).await? {
            Purchased::Ordered { order, virtual_machine } => (order.accepted()?, virtual_machine.map(|assigned| assigned.id)),
            Purchased::Paying(order) => (order.accepted()?, None),
        };
        Ok(Submission { id: machine.map(|id| id.to_string()), operation: Some(Receipt::Purchase(Purchase { origin: Origin::Order { order, machine }, setup }).into()) })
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

    fn is_here(&self, server: &VirtualMachine) -> bool { self.location().contains(PROVIDER, &server.identified().location) }

    async fn install(&self, machine: &str, setup: &Setup) -> Result<(), ProviderError> {
        match self.client.submit(Method::POST, path(machine, "setup"), Some(setup)).await {
            Ok(()) => Ok(()),
            Err(error) => self.server(machine).await.ok().flatten().is_some_and(|server| server.is_named(&setup.hostname)).ok_or(error),
        }
    }
}
