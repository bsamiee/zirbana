use core::{cmp::Reverse, num::NonZero};
use std::collections::HashMap;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join3};
use itertools::Itertools;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::hostinger::{MinorUnits, Subscription, SubscriptionStatus};
use zirbana_accounts::http::omit_nulls;
use zirbana_accounts::{Condition, Identity, Kind, Natives, Observation, Operation, Owner, Progress, ProviderError, Refusal, Scope};

use super::plans::plans;
use super::{Account, PROVIDER, Plans, Receipt, State, VirtualMachine, path};
use crate::accounts::{Compute, Orphan, Suppliers};
use crate::machines::{BootDisk, Machine, Request};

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
pub(super) struct Setup {
    template_id: NonZero<u64>,
    data_center_id: NonZero<u64>,
    hostname: String,
    ssh_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    post_install_script_id: Option<NonZero<u64>>,
}

impl Setup {
    pub(super) fn new(account: &Account, request: &Request<'_>, owner: Uuid) -> Result<Self, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let is_plain = request.network.is_none() && request.boot == BootDisk::default();
        is_plain.ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the plan fixes a VPS's network and disk")))?;
        (launch.post_install_script.is_some() || request.port.is_none() && request.user == "root")
            .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Hostinger admits `root` on port 22. Name a post-install script that sets up another login")))?;
        Ok(Self {
            template_id: launch.template,
            data_center_id: account.region()?.parse().map_err(ProviderError::sdk(PROVIDER, "read the data center ID"))?,
            hostname: format!("{}.internal", Owner::name("vm", owner)),
            ssh_keys: vec![request.public_key.to_owned()],
            post_install_script_id: launch.post_install_script,
        })
    }
}

// --- [ORDERS]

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
pub(super) enum Purchased {
    Ordered { order: Order, virtual_machine: Option<Assigned> },
    Paying(Order),
}

#[derive(Deserialize)]
pub(super) struct Assigned {
    pub(super) id: NonZero<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UpgradeEstimate {
    pub currency: String,
    pub subtotal: Option<MinorUnits>,
    pub discount: Option<MinorUnits>,
    pub tax: Option<MinorUnits>,
    pub total: Option<MinorUnits>,
    pub credits_applied: Option<MinorUnits>,
    pub amount_due: Option<MinorUnits>,
}

impl UpgradeEstimate {
    pub fn amount(&self, units: Option<MinorUnits>) -> Option<Decimal> { units?.in_currency(&self.currency) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Compute for Account {
    fn suppliers(&self) -> Suppliers<'_> { Suppliers { .. } }

    async fn orphans(&self, request: &Request<'_>) -> Result<Vec<Orphan>, ProviderError> {
        let item = request.size.name(PROVIDER)?;
        let (plans, subscriptions, servers) = join3(plans(&self.client), self.client.subscriptions(), self.rows((), None).try_collect::<Vec<_>>()).await;
        let (plans, subscriptions, servers) = (plans?, subscriptions?, servers?);
        let sold = plans
            .iter()
            .find(|plan| plan.id.as_deref() == Some(item))
            .ok_or_else(|| PROVIDER.refuse(item, Refusal::State("the VPS catalog no longer lists the plan, so its purchases are not found")))?;
        let listed = Plans(Some(Ok(plans.clone())));
        let mut delivered = servers.into_iter().filter_map(|server| Some((server.subscription_id.clone()?, server))).collect::<HashMap<_, _>>();
        let is_unclaimed = |server: &VirtualMachine| {
            let is_untouched = server.owner().is_none() && matches!(server.state, State::Initial | State::Creating | State::Error);
            is_untouched && self.location().contains(&server.location())
        };
        let orphans = subscriptions.into_iter().filter(|subscription| !subscription.is_ending()).filter_map(|subscription| {
            let server = delivered.remove(&subscription.id);
            let total = subscription.amount(subscription.total_price);
            let plan = server.as_ref().and_then(|server| server.plan.clone()).or(subscription.name).filter(|name| sold.is_named(name))?;
            server.as_ref().is_none_or(is_unclaimed).then(|| {
                let machine = server.map(|server| Machine::observe(self, server, &listed)).transpose()?;
                Ok::<_, ProviderError>(Orphan { subscription: subscription.id, machine, plan, total, currency: subscription.currency_code, bought_at: subscription.created_at })
            })
        });
        let orphans = orphans.collect::<Result<Vec<_>, _>>()?;
        Ok(orphans.into_iter().sorted_by_key(|orphan| Reverse(orphan.bought_at)).collect())
    }

    async fn set_up(&self, machine: &Observation<Machine>, request: &Request<'_>, owner: Uuid) -> Result<Operation, ProviderError> {
        let (server, setup) = (Machine::current(self, machine).await?, Setup::new(self, request, owner)?);
        let is_ordered = request.size.fits(&machine.observed) == Ok(true);
        is_ordered.ok_or_else(|| PROVIDER.refuse(server.id, "its plan is another than the order names, or was not read"))?;
        let machine = Some(server.id);
        self.advance(Some(server), Some(&setup.hostname), Some(&setup)).await?;
        Ok(Receipt::Delivery { order: None, machine, setup }.into())
    }

    async fn cancel(&self, orphan: &Orphan) -> Result<Operation, ProviderError> { self.end_renewal(&orphan.subscription, orphan.machine.as_ref().map(|server| &server.identity)).await }
}

impl Account {
    // --- [DELIVERY]

    pub(super) async fn deliver(&self, order: Option<&Order>, machine: Option<NonZero<u64>>, setup: &Setup) -> Result<Progress, ProviderError> {
        let paid = order.and_then(|order| order.subscription_id.as_deref());
        let server = match machine {
            Some(id) => self.server(&id.to_string()).await?,
            None => {
                let is_delivered = |server: &VirtualMachine| paid.map_or_else(|| server.is_named(&setup.hostname), |paid| server.subscription_id.as_deref() == Some(paid));
                let servers = self.rows((), None).try_collect::<Vec<_>>().await?;
                PROVIDER.unique(format_args!("the order of {}", setup.hostname), servers.into_iter().filter(is_delivered))?
            }
        };
        match (server, order) {
            (Some(server), _) if server.subscription_id.as_deref().zip(paid).is_some_and(|(current, paid)| current != paid) => Err(PROVIDER.refuse(server.id, Refusal::Replaced)),
            (None, Some(order)) => {
                let subscription = OptionFuture::from(paid.map(|id| self.client.subscription(id))).await.transpose()?.flatten();
                Ok(match subscription.and_then(|subscription| subscription.status) {
                    Some(status @ (SubscriptionStatus::Cancelled | SubscriptionStatus::Transferred)) => Progress::Failed { reason: format!("the subscription of order {} is {status}", order.id) },
                    _ => order.payment(&format!("If its VPS already waits for setup in hPanel, set it up there with the hostname {}", setup.hostname)),
                })
            }
            (server, _) => self.advance(server, Some(&setup.hostname), Some(setup)).await,
        }
    }

    pub(super) async fn advance(&self, server: Option<VirtualMachine>, hostname: Option<&str>, setup: Option<&Setup>) -> Result<Progress, ProviderError> {
        let Some(server) = server else { return Ok(Progress::Failed { reason: "its VPS no longer exists".to_owned() }) };
        let (id, is_named) = (server.id.to_string(), hostname.is_none_or(|hostname| server.is_named(hostname)));
        let is_elsewhere = server.data_center_id.zip(setup).is_some_and(|(center, setup)| center != setup.data_center_id);
        let waiting = Progress::Pending { after: None };
        match (server.condition(), hostname, setup) {
            _ if is_elsewhere => Err(PROVIDER.refuse(id, Refusal::Replaced)),
            _ if server.owner().is_some() && !is_named => Err(PROVIDER.refuse(id, Refusal::Foreign)),
            (Condition::Leaving, ..) => Ok(Progress::Failed { reason: format!("VPS {id} is {}", server.state) }),
            (Condition::Failed(remedy), ..) => Ok(Progress::Awaiting(remedy)),
            (Condition::Pending, _, Some(setup)) if server.state == State::Initial && !is_named && !server.is_locked() => {
                let Err(error) = self.client.submit(Method::POST, path(&id, "setup"), Some(setup)).await else { return Ok(waiting) };
                let current = self.server(&id).await.ok().flatten();
                current.is_some_and(|server| server.is_named(&setup.hostname)).then_some(waiting).ok_or(error)
            }
            (Condition::Ready, Some(hostname), _) if !is_named => self.client.submit(Method::PUT, path(&id, "hostname"), Some(&json!({ "hostname": hostname }))).await.map(|_| waiting),
            (Condition::Ready, ..) => Ok(Progress::Finished),
            (Condition::Pending, ..) => Ok(waiting),
        }
    }

    // --- [SUBSCRIPTIONS]

    pub async fn subscription(&self, machine: &Observation<Machine>) -> Result<Subscription, ProviderError> {
        let server = Machine::current(self, machine).await?;
        let subscription = self.client.subscription(server.subscription()?).await?;
        subscription.ok_or_else(|| PROVIDER.refuse(format_args!("the subscription of VPS {}", server.id), Refusal::Absent))
    }

    pub async fn estimate_upgrade(&self, subscription: &Subscription, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        self.client.ask(["billing", "v1", "subscriptions", &subscription.id, "upgrade", "estimate"], &json!({ "item_price_id": price })).await
    }

    pub async fn upgrade(&self, machine: &Observation<Machine>, price: &str, payment_method: Option<NonZero<u64>>) -> Result<Operation, ProviderError> {
        let server = Machine::current(self, machine).await?;
        let body = omit_nulls(json!({ "item_price_id": price, "payment_method_id": payment_method }));
        let order: Order = self.client.write(Method::POST, ["billing", "v1", "subscriptions", server.subscription()?, "upgrade"], &body).await?;
        Ok(Receipt::Upgrade { order: order.accepted()?, machine: machine.identity.id.clone(), from: server.plan }.into())
    }

    pub(super) async fn end_renewal(&self, subscription: &str, machine: Option<&Identity>) -> Result<Operation, ProviderError> {
        let subscription = self.client.set_renewal(subscription, false).await?.id;
        Ok(machine.map_or_default(|machine| Receipt::Ending { machine: machine.id.clone(), subscription }.into()))
    }
}
