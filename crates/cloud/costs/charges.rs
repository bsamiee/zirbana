use core::fmt::{self, Debug};
use core::ops::Range;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, future::join4, stream::BoxStream};
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Owner, ProviderError};

use crate::{Gap, rates::Currency};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "hostinger")]
mod hostinger;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Billing: Debug + Send + Sync {
    fn charges(&self, period: Range<Date>, at: Timestamp) -> BoxStream<'_, Result<Charge, ProviderError>>;

    async fn billing_account_id(&self) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn balances(&self) -> Result<Vec<Balance>, ProviderError> { Ok(Vec::new()) }

    async fn subscriptions(&self) -> Result<Vec<Subscription>, ProviderError> { Ok(Vec::new()) }

    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Statement {
        let charges = self.charges(period, at).collect::<Vec<_>>();
        let (account, balances, subscriptions, charges) = join4(self.billing_account_id(), self.balances(), self.subscriptions(), charges).await;
        let (charges, missing): (Vec<_>, Vec<_>) = charges.into_iter().partition_result();
        let unread = [account.as_ref().err(), balances.as_ref().err(), subscriptions.as_ref().err()].into_iter().flatten();
        let gaps = unread.chain(&missing).map(Gap::from).collect();
        Statement {
            billing_account_ids: charges.iter().filter_map(|charge| charge.billing_account_id.clone()).chain(account.ok().flatten()).collect(),
            charges: charges.into_iter().sorted_by_key(|charge| charge.period_start).collect(),
            balances: balances.unwrap_or_default(),
            subscriptions: subscriptions.unwrap_or_default(),
            gaps,
        }
    }
}

// --- [STATEMENTS]

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[schemars(description = "Accounts that pay the charges. A Google Cloud project has several after it moved between them.")]
    pub billing_account_ids: BTreeSet<String>,
    pub charges: Vec<Charge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub balances: Vec<Balance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<Subscription>,
    #[schemars(description = "Charges that nobody reports, and reads that failed.")]
    pub gaps: BTreeSet<Gap>,
}

impl fmt::Display for Statement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}", self.billing_account_ids.iter().format_with(" · ", |account, write| write(&format_args!("account {account}"))))?;
        self.balances.iter().try_for_each(|balance| writeln!(out, "    {balance}"))?;
        self.subscriptions.iter().try_for_each(|subscription| writeln!(out, "    subscription · {subscription}"))?;
        self.charges.iter().try_for_each(|charge| writeln!(out, "    {charge}"))?;
        self.gaps.iter().try_for_each(|gap| writeln!(out, "    {gap}"))
    }
}

// --- [CHARGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
pub enum ChargeCategory {
    Usage,
    Purchase,
    Tax,
    Credit,
    Adjustment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Charge {
    #[serde(rename = "chargePeriodStart")]
    #[schemars(with = "String")]
    pub period_start: Date,
    #[serde(rename = "chargeCategory")]
    pub category: ChargeCategory = ChargeCategory::Usage,
    #[schemars(with = "String")]
    pub billed_cost: Decimal,
    pub billing_currency: Currency,
    #[schemars(description = "Account that pays, where the charge itself names one.")]
    pub billing_account_id: Option<String> = None,
    #[serde(rename = "consumedQuantity")]
    #[schemars(with = "Option<String>")]
    pub quantity: Option<Decimal> = None,
    #[serde(rename = "consumedUnit")]
    pub unit: Option<String> = None,
    pub service_name: Option<String> = None,
    pub region_id: Option<String> = None,
    pub sku_id: Option<String> = None,
    pub resource_id: Option<String> = None,
    pub owner: Option<Owner> = None,
    pub resource_group: Option<String> = None,
    pub sub_account_id: Option<String> = None,
    #[serde(rename = "chargeDescription")]
    pub description: Option<String> = None,
    #[serde(default)]
    pub estimated: bool = false,
}

impl fmt::Display for Charge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} · {} {} · {}", self.period_start, self.billed_cost, self.billing_currency, self.category)?;
        let parts = [&self.region_id, &self.service_name, &self.sku_id, &self.resource_id, &self.resource_group, &self.sub_account_id, &self.description];
        parts.into_iter().flatten().try_for_each(|part| write!(out, " · {part}"))?;
        self.owner.iter().try_for_each(|owner| write!(out, " · {owner}"))?;
        out.write_str(if self.estimated { " · estimated" } else { "" })
    }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("balance · {name} {amount} {billing_currency} · reported {reported}")]
pub struct Balance {
    pub name: String,
    #[schemars(with = "String")]
    pub amount: Decimal,
    pub billing_currency: Currency,
    #[schemars(with = "String")]
    pub reported: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<String>,
    pub billing_currency: Option<Currency>,
    #[schemars(with = "Option<String>")]
    pub total_price: Option<Decimal>,
    #[schemars(with = "Option<String>")]
    pub renewal_price: Option<Decimal>,
    #[schemars(description = "Time between two charges, such as `1 month`.")]
    pub billing_period: Option<String>,
    pub is_auto_renewed: Option<bool>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub next_billing_at: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub expires_at: Option<Timestamp>,
}

impl fmt::Display for Subscription {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let currency = self.billing_currency.map_or_default(|currency| format!(" {currency}"));
        let texts = [Some(&self.id), self.name.as_ref(), self.status.as_ref()].map(|text| text.filter(|text| !text.is_empty()).cloned());
        let amounts = [("total", self.total_price), ("renewal", self.renewal_price)].map(|(name, amount)| amount.map(|amount| format!("{name} {amount}{currency}")));
        let dates = [("next charge", self.next_billing_at), ("ends", self.expires_at)].map(|(name, at)| at.map(|at| format!("{name} {at}")));
        let renewal = self.is_auto_renewed.map(|renews| if renews { "auto-renew" } else { "no auto-renew" }.to_owned());
        write!(out, "{}", texts.into_iter().chain(amounts).chain(dates).chain([renewal]).flatten().format(" · "))
    }
}
