use core::fmt::Debug;
use core::ops::Range;

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;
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
    pub balances: Vec<Balance>,
    #[cfg(feature = "hostinger")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<Subscription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_billing: Option<ProjectBilling>,
    pub warnings: Vec<String>,
}

impl Statement {
    #[must_use]
    pub fn new(provider: Provider, billing_account_id: Option<String>, billing_period: Range<Date>, charges: impl IntoIterator<Item = Result<Charge, String>>) -> Self {
        let (charges, warnings): (Vec<Charge>, Vec<String>) = itertools::Itertools::partition_result(charges.into_iter());
        let charges = charges.into_iter().filter(|charge| billing_period.contains(&charge.period_start)).collect();
        Self {
            provider,
            billing_account_id,
            billing_period,
            charges,
            balances: Vec::new(),
            #[cfg(feature = "hostinger")]
            subscriptions: Vec::new(),
            project_billing: None,
            warnings,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Charge {
    #[serde(rename = "chargePeriodStart")]
    pub period_start: Date,
    #[serde(rename = "chargeCategory")]
    pub category: ChargeCategory,
    pub billed_cost: Decimal,
    pub billing_currency: String,
    #[serde(rename = "consumedQuantity")]
    pub quantity: Option<Decimal>,
    #[serde(rename = "consumedUnit")]
    pub unit: Option<String>,
    pub service_name: Option<String>,
    pub region_id: Option<String>,
    pub sku_id: Option<String>,
    pub resource_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String>,
    #[serde(rename = "chargeDescription")]
    pub description: Option<String>,
    pub estimated: bool,
}

impl Charge {
    #[must_use]
    pub const fn new(period_start: Date, billed_cost: Decimal, billing_currency: String) -> Self {
        Self {
            period_start,
            category: ChargeCategory::Usage,
            billed_cost,
            billing_currency,
            quantity: None,
            unit: None,
            service_name: None,
            region_id: None,
            sku_id: None,
            resource_id: None,
            owner: None,
            resource_group: None,
            sub_account_id: None,
            description: None,
            estimated: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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
