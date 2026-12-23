use core::fmt::Debug;
use core::ops::Range;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;
use zirbana_accounts::{Provider, ProviderError};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "hostinger")]
pub mod hostinger;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait BillingProvider: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct BillingAccount(Arc<dyn BillingProvider>);

impl<P> From<P> for BillingAccount
where P: BillingProvider + 'static
{
    fn from(provider: P) -> Self { Self(Arc::new(provider)) }
}

impl BillingAccount {
    #[must_use]
    pub fn provider(&self) -> Provider { self.0.provider() }

    pub async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        (!period.is_empty()).ok_or_else(|| ProviderError::configuration(self.provider(), format_args!("the billing period from {}", period.start), "it ends before it starts"))?;
        self.0.read(period).await
    }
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<Subscription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_billing: Option<ProjectBilling>,
    pub warnings: Vec<String>,
}

impl Statement {
    #[must_use]
    pub fn new(provider: Provider, billing_account_id: Option<String>, billing_period: Range<Date>, (charges, warnings): (Vec<Charge>, Vec<String>)) -> Self {
        let charges = charges.into_iter().filter(|charge| billing_period.contains(&charge.period_start)).collect();
        Self { provider, billing_account_id, billing_period, charges, balances: Vec::new(), subscriptions: Vec::new(), project_billing: None, warnings }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Charge {
    #[serde(rename = "chargePeriodStart")]
    pub period_start: Date,
    pub billed_cost: Decimal,
    pub billing_currency: String,
    pub service_name: Option<String>,
    pub region_id: Option<String>,
    pub sku_id: Option<String>,
    pub resource_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_account_id: Option<String>,
    #[serde(rename = "chargeDescription")]
    pub description: Option<String>,
    pub estimated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Balance {
    pub name: &'static str,
    pub amount: Decimal,
    pub reported: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<String>,
    pub currency: Option<String>,
    pub total_price: Option<Decimal>,
    pub renewal_price: Option<Decimal>,
    pub billing_period: Option<u32>,
    pub billing_period_unit: Option<String>,
    pub created: Option<Timestamp>,
    pub renews: Option<bool>,
    pub next_charge: Option<Timestamp>,
    pub ends: Option<Timestamp>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub upgrade_prices: Vec<UpgradePrice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradePrice {
    pub item_price_id: Option<String>,
    pub price: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectBilling {
    pub project_id: String,
    pub billing_enabled: bool,
}
