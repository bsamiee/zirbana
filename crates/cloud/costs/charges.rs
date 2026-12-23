use core::ops::Range;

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

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum BillingAccount {
    #[cfg(feature = "aws")]
    Aws(Box<aws::BillingAccount>),
    #[cfg(feature = "azure")]
    Azure(azure::BillingAccount),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::BillingAccount),
    #[cfg(feature = "google")]
    Google(google::BillingAccount),
    #[cfg(feature = "hostinger")]
    Hostinger(hostinger::BillingAccount),
}

impl BillingAccount {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
            #[cfg(feature = "hostinger")]
            Self::Hostinger(_) => Provider::Hostinger,
        }
    }

    pub async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        (!period.is_empty()).ok_or_else(|| ProviderError::sdk(self.provider(), "select a billing period")(format!("{} must precede {}", period.start, period.end)))?;
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(account) => account.read(period).await,
            #[cfg(feature = "azure")]
            Self::Azure(account) => account.read(period).await,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(account) => account.read(period).await,
            #[cfg(feature = "google")]
            Self::Google(account) => account.read(period).await,
            #[cfg(feature = "hostinger")]
            Self::Hostinger(account) => account.read(period).await,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Statement {
    pub provider: Provider,
    pub billing_account_id: Option<String>,
    pub billing_period: Range<Date>,
    pub charges: Vec<Charge>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Details>,
    pub warnings: Vec<String>,
}

impl Statement {
    fn new(provider: Provider, billing_account_id: Option<String>, billing_period: Range<Date>, (charges, warnings): (Vec<Charge>, Vec<String>)) -> Self {
        let charges = charges.into_iter().filter(|charge| billing_period.contains(&charge.period_start)).collect();
        Self { provider, billing_account_id, billing_period, charges, details: None, warnings }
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
    #[serde(rename = "chargeDescription")]
    pub description: Option<String>,
    pub estimated: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Details {
    #[cfg(feature = "digitalocean")]
    Balance(digitalocean::Balance),
    #[cfg(feature = "google")]
    ProjectBilling(google::ProjectBilling),
    #[cfg(feature = "hostinger")]
    Subscriptions(Vec<zirbana_accounts::hostinger::Subscription>),
}
