use core::num::NonZero;

use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use zirbana_accounts::hostinger::{MinorUnits, Subscription};
use zirbana_accounts::http::omit_nulls;
use zirbana_accounts::{Identity, Observation, Operation, Progress, ProviderError, Refusal};

use super::orders::Order;
use super::{Account, PROVIDER, Receipt, gone};
use crate::machines::{Machine, PowerState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(bound(deserialize = "Amount: Deserialize<'de> + From<MinorUnits>"))]
pub struct UpgradeEstimate<Amount = Decimal> {
    pub currency: String,
    pub subtotal: Option<Amount>,
    pub discount: Option<Amount>,
    pub tax: Option<Amount>,
    pub total: Option<Amount>,
    pub credits_applied: Option<Amount>,
    pub amount_due: Option<Amount>,
}

impl UpgradeEstimate<MinorUnits> {
    fn in_major_units(self) -> UpgradeEstimate {
        let Self { currency, subtotal, discount, tax, total, credits_applied, amount_due } = self;
        let [subtotal, discount, tax, total, credits_applied, amount_due] = [subtotal, discount, tax, total, credits_applied, amount_due].map(|units| units?.in_currency(&currency));
        UpgradeEstimate { currency, subtotal, discount, tax, total, credits_applied, amount_due }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Upgrade {
    order: Order,
    machine: String,
    from: Option<String>,
}

impl Upgrade {
    pub(super) async fn progress(&self, account: &Account) -> Result<Progress, ProviderError> {
        Ok(match account.server(&self.machine).await? {
            None => gone(&self.machine),
            Some(server) if server.plan == self.from => self.order.payment(&format!("VPS {} keeps its plan until then", self.machine)),
            Some(server) if server.is_ready() => Progress::Finished,
            Some(_) => Progress::Pending { after: None },
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Ending {
    machine: String,
    subscription: String,
}

impl Ending {
    pub(super) async fn progress(&self, account: &Account) -> Result<Progress, ProviderError> {
        let Self { machine, subscription } = self;
        Ok(match account.server(machine).await?.map(|server| server.state.power()) {
            None | Some(PowerState::Deleted) => Progress::Finished,
            Some(_) => match account.client.subscription(subscription).await? {
                Some(Subscription { is_auto_renewed: Some(true), .. }) => Progress::Failed { reason: format!("VPS {machine} stays, as subscription {subscription} still renews") },
                ending => Progress::Ending { at: ending.and_then(|ending| ending.expires_at) },
            },
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn subscription(&self, machine: &Observation<Machine>) -> Result<Subscription, ProviderError> {
        let server = self.current(machine).await?;
        let subscription = self.client.subscription(server.subscription()?).await?;
        subscription.ok_or_else(|| PROVIDER.refuse(format_args!("the subscription of VPS {}", server.id), Refusal::Absent))
    }

    pub async fn estimate_upgrade(&self, subscription: &Subscription, price: &str) -> Result<UpgradeEstimate, ProviderError> {
        let path = ["billing", "v1", "subscriptions", &subscription.id, "upgrade", "estimate"];
        self.client.ask::<UpgradeEstimate<MinorUnits>>(path, &json!({ "item_price_id": price })).await.map(UpgradeEstimate::in_major_units)
    }

    pub async fn upgrade(&self, machine: &Observation<Machine>, price: &str, payment_method: Option<NonZero<u64>>) -> Result<Operation, ProviderError> {
        let server = self.current(machine).await?;
        let body = omit_nulls(json!({ "item_price_id": price, "payment_method_id": payment_method }));
        let order: Order = self.client.write(Method::POST, ["billing", "v1", "subscriptions", server.subscription()?, "upgrade"], &body).await?;
        Ok(Receipt::Upgrade(Upgrade { order: order.accepted()?, machine: machine.identity.id.clone(), from: server.plan }).into())
    }

    pub(super) async fn end_renewal(&self, subscription: &str, machine: Option<&Identity>) -> Result<Option<Operation>, ProviderError> {
        let subscription = self.client.set_renewal(subscription, false).await?.id;
        Ok(machine.map(|machine| Receipt::Ending(Ending { machine: machine.id.clone(), subscription }).into()))
    }
}
