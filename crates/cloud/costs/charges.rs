use core::fmt::Debug;
use core::ops::Range;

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

impl Statement {
    pub fn new(provider: Provider, billing_account_id: Option<String>, billing_period: Range<Date>, charges: impl IntoIterator<Item = Result<Charge, ProviderError>>) -> Self {
        let (charges, failures): (Vec<_>, Vec<_>) = charges.into_iter().filter_ok(|charge| billing_period.contains(&charge.period_start)).partition_result();
        Self { provider, billing_account_id, billing_period, charges, warnings: failures.iter().map(ToString::to_string).collect(), .. }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChargeCategory {
    Usage,
    Purchase,
    Tax,
    Credit,
    Adjustment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Balance {
    pub name: &'static str,
    pub amount: Decimal,
    pub reported: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectBilling {
    pub project_id: String,
    pub billing_enabled: bool,
}
