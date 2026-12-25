use core::fmt::{self, Debug};
use core::ops::Range;
use std::error::Report;

use async_trait::async_trait;
use itertools::Itertools;
use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
#[cfg(feature = "hostinger")]
use zirbana_accounts::hostinger::Subscription;
use zirbana_accounts::{Owner, Provider, ProviderError};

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
    async fn statement(&self, period: Range<Date>, at: Timestamp) -> Result<Statement, ProviderError>;
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    pub provider: Provider,
    pub billing_account_id: Option<String>,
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

impl fmt::Display for Statement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.provider)?;
        self.billing_account_id.iter().try_for_each(|account| write!(out, " account {account}"))?;
        self.project_billing.iter().try_for_each(|billing| {
            let status = if billing.billing_enabled { "billing enabled" } else { "billing disabled" };
            write!(out, " · project {} · {status}", billing.project_id)
        })?;
        writeln!(out)?;
        self.balances.iter().try_for_each(|balance| {
            write!(out, "    balance · {} {} {}", balance.name, balance.amount, balance.billing_currency)?;
            balance.reported.iter().try_for_each(|at| write!(out, " · reported {at}"))?;
            writeln!(out)
        })?;
        #[cfg(feature = "hostinger")]
        self.subscriptions.iter().try_for_each(|subscription| {
            write!(out, "    subscription · {}", subscription.id)?;
            [subscription.name.as_deref(), subscription.status.as_deref()].into_iter().flatten().filter(|part| !part.is_empty()).try_for_each(|part| write!(out, " · {part}"))?;
            [("total", subscription.total_price), ("renewal", subscription.renewal_price)].into_iter().filter_map(|(kind, amount)| Some((kind, amount?))).try_for_each(|(kind, amount)| {
                write!(out, " · {kind} {amount}")?;
                subscription.currency_code.iter().try_for_each(|currency| write!(out, " {currency}"))
            })?;
            subscription.next_billing_at.iter().try_for_each(|at| write!(out, " · next charge {at}"))?;
            subscription.expires_at.iter().try_for_each(|at| write!(out, " · ends {at}"))?;
            subscription.is_auto_renewed.iter().try_for_each(|renews| write!(out, " · {}", if *renews { "auto-renew" } else { "no auto-renew" }))?;
            writeln!(out)
        })?;
        self.charges.iter().try_for_each(|charge| {
            write!(out, "    {} · {} {} · {}", charge.period_start, charge.billed_cost, charge.billing_currency, charge.category)?;
            [
                charge.region_id.as_deref(),
                charge.service_name.as_deref(),
                charge.sku_id.as_deref(),
                charge.resource_id.as_deref(),
                charge.resource_group.as_deref(),
                charge.sub_account_id.as_deref(),
                charge.description.as_deref(),
                charge.owner.as_ref().map(ToString::to_string).as_deref(),
                charge.estimated.then_some("estimated"),
            ]
            .into_iter()
            .flatten()
            .try_for_each(|part| write!(out, " · {part}"))?;
            writeln!(out)
        })?;
        self.warnings.iter().try_for_each(|warning| writeln!(out, "    Unknown · {warning}"))
    }
}

impl Statement {
    pub fn new(provider: Provider, billing_account_id: Option<String>, billing_period: Range<Date>, charges: impl IntoIterator<Item = Result<Charge, ProviderError>>) -> Self {
        let (charges, failures): (Vec<Charge>, Vec<_>) = charges.into_iter().filter_ok(|charge| billing_period.contains(&charge.period_start)).partition_result();
        let charges = charges.into_iter().sorted_by_key(|charge| charge.period_start).collect();
        let warnings = failures.into_iter().map(|failure| Report::new(failure).to_string()).collect();
        Self { provider, billing_account_id, billing_period, charges, warnings, .. }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Charge {
    #[serde(rename = "chargePeriodStart")]
    pub period_start: Date,
    #[serde(rename = "chargeCategory")]
    pub category: ChargeCategory = ChargeCategory::Usage,
    pub billed_cost: Decimal,
    pub billing_currency: String,
    #[serde(rename = "consumedQuantity")]
    pub quantity: Option<Decimal> = None,
    #[serde(rename = "consumedUnit")]
    pub unit: Option<String> = None,
    pub service_name: Option<String> = None,
    pub region_id: Option<String> = None,
    pub sku_id: Option<String> = None,
    pub resource_id: Option<String> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_group: Option<String> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String> = None,
    #[serde(rename = "chargeDescription")]
    pub description: Option<String> = None,
    #[serde(default)]
    pub estimated: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
pub enum ChargeCategory {
    Usage,
    Purchase,
    Tax,
    Credit,
    Adjustment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Balance {
    pub name: &'static str,
    pub amount: Decimal,
    pub billing_currency: String,
    pub reported: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectBilling {
    pub project_id: String,
    pub billing_enabled: bool,
}
