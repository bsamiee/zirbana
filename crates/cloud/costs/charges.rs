use core::fmt::{self, Debug};
#[cfg(feature = "hostinger")]
use core::iter;
use core::ops::Range;
use std::error::Report;

use async_trait::async_trait;
use itertools::Itertools;
use jiff::{Timestamp, civil::Date};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Owner, Provider, ProviderError};
#[cfg(feature = "hostinger")]
use zirbana_accounts::{
    Refusal,
    hostinger::{Client, Subscription},
};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Billing: Debug + Send + Sync {
    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Result<Statement, ProviderError>;
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    pub provider: Provider,
    pub billing_account_id: Option<String>,
    #[schemars(with = "Range<String>")]
    pub billing_period: Range<Date>,
    pub charges: Vec<Charge>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub balances: Vec<Balance> = Vec::new(),
    #[cfg(feature = "hostinger")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<Subscription> = Vec::new(),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_billing: Option<ProjectBilling> = None,
    pub warnings: Vec<String>,
}

impl Statement {
    pub fn new(provider: Provider, billing_account_id: Option<String>, billing_period: Range<Date>, charges: impl IntoIterator<Item = Result<Charge, ProviderError>>) -> Self {
        let (charges, failures): (Vec<Charge>, Vec<_>) = charges.into_iter().filter_ok(|charge| billing_period.contains(&charge.period_start)).partition_result();
        let charges = charges.into_iter().sorted_by_key(|charge| charge.period_start).collect();
        let warnings = failures.into_iter().map(|failure| Report::new(failure).to_string()).collect();
        Self { provider, billing_account_id, billing_period, charges, warnings, .. }
    }
}

impl fmt::Display for Statement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.provider)?;
        self.billing_account_id.iter().try_for_each(|account| write!(out, " account {account}"))?;
        self.project_billing.iter().try_for_each(|billing| write!(out, " · {billing}"))?;
        writeln!(out)?;
        self.balances.iter().try_for_each(|balance| writeln!(out, "    {balance}"))?;
        #[cfg(feature = "hostinger")]
        self.subscriptions.iter().try_for_each(|subscription| {
            let currency = subscription.currency_code.as_ref().map_or_default(|code| format!(" {code}"));
            let texts = [&subscription.name, &subscription.status].map(|text| text.clone().filter(|text| !text.is_empty()));
            let amounts = [("total", subscription.total_price), ("renewal", subscription.renewal_price)].map(|(name, amount)| amount.map(|amount| format!("{name} {amount}{currency}")));
            let dates = [("next charge", subscription.next_billing_at), ("ends", subscription.expires_at)].map(|(name, at)| at.map(|at| format!("{name} {at}")));
            let renewal = subscription.is_auto_renewed.map(|renews| if renews { "auto-renew" } else { "no auto-renew" }.to_owned());
            writeln!(out, "    subscription · {}", iter::once(Some(subscription.id.clone())).chain(texts).chain(amounts).chain(dates).chain([renewal]).flatten().format(" · "))
        })?;
        self.charges.iter().try_for_each(|charge| writeln!(out, "    {charge}"))?;
        self.warnings.iter().try_for_each(|warning| writeln!(out, "    Unknown · {warning}"))
    }
}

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
    pub billing_currency: String,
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
        let named = [&self.region_id, &self.service_name, &self.sku_id, &self.resource_id, &self.resource_group, &self.sub_account_id, &self.description];
        named.into_iter().flatten().try_for_each(|part| write!(out, " · {part}"))?;
        self.owner.iter().try_for_each(|owner| write!(out, " · {owner}"))?;
        out.write_str(if self.estimated { " · estimated" } else { "" })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("balance · {name} {amount} {billing_currency} · reported {reported}")]
pub struct Balance {
    pub name: &'static str,
    #[schemars(with = "String")]
    pub amount: Decimal,
    pub billing_currency: &'static str,
    #[schemars(with = "String")]
    pub reported: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("project {project_id} · billing {}", if *billing_enabled { "enabled" } else { "disabled" })]
pub struct ProjectBilling {
    pub project_id: String,
    pub billing_enabled: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "hostinger")]
#[async_trait]
impl Billing for Client {
    async fn statement(&self, period: Range<Date>, _: Timestamp) -> Result<Statement, ProviderError> {
        let unavailable = Provider::Hostinger.refuse("the charges of the period", Refusal::Unsupported("Hostinger reports what each subscription costs, not what was charged"));
        Ok(Statement { subscriptions: self.subscriptions().await?, ..Statement::new(Provider::Hostinger, None, period, [Err(unavailable)]) })
    }
}
