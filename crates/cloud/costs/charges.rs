use core::fmt::{self, Debug};
use core::{iter::Sum, ops::Range};
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, future::join_all, stream::BoxStream};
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
    fn parts(&self, period: Range<Date>, at: Timestamp) -> Vec<BoxStream<'_, Result<Statement, ProviderError>>>;

    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Statement {
        let reads = Some(period.clone()).filter(|period| !period.is_empty()).map_or_default(|period| self.parts(period, at));
        let parts = join_all(reads.into_iter().map(StreamExt::collect::<Vec<_>>)).await.into_iter().flatten();
        let whole = parts.map(|part| part.unwrap_or_else(|failure| Statement { gaps: [Gap::from(&failure)].into(), .. })).sum::<Statement>();
        let charges = whole.charges.into_iter().filter(|charge| period.contains(&charge.period_start)).sorted_by_key(|charge| charge.period_start);
        Statement { charges: charges.collect(), ..whole }
    }
}

// --- [STATEMENTS]

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[schemars(description = "Accounts that pay the charges. A Google Cloud project has several after it moved between them.")]
    pub billing_account_ids: BTreeSet<String> = BTreeSet::new(),
    pub charges: Vec<Charge> = Vec::new(),
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub balances: Vec<Balance> = Vec::new(),
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<Subscription> = Vec::new(),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_billing: Option<ProjectBilling> = None,
    #[schemars(description = "Charges that nobody reports, and reads that failed.")]
    pub gaps: BTreeSet<Gap> = BTreeSet::new(),
}

impl From<Charge> for Statement {
    fn from(charge: Charge) -> Self { Self { charges: vec![charge], .. } }
}

impl Sum for Statement {
    fn sum<I: Iterator<Item = Self>>(parts: I) -> Self {
        parts.fold(Self { .. }, |mut whole, part| {
            whole.billing_account_ids.extend(part.billing_account_ids);
            whole.charges.extend(part.charges);
            whole.balances.extend(part.balances);
            whole.subscriptions.extend(part.subscriptions);
            whole.gaps.extend(part.gaps);
            Self { project_billing: whole.project_billing.or(part.project_billing), ..whole }
        })
    }
}

impl fmt::Display for Statement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let accounts = self.billing_account_ids.iter().map(|account| format!("account {account}"));
        writeln!(out, "{}", accounts.chain(self.project_billing.iter().map(ToString::to_string)).format(" · "))?;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("project {project_id} · billing {}", if *billing_enabled { "enabled" } else { "disabled" })]
pub struct ProjectBilling {
    pub project_id: String,
    pub billing_enabled: bool,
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
