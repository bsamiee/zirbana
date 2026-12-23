use core::ops::Range;

use jiff::Timestamp;
use jiff::civil::Date;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use zirbana_accounts::hostinger::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Details, Statement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BillingAccount {
    pub client: Client,
}

impl BillingAccount {
    pub async fn read(&self, period: Range<Date>) -> Result<Statement, ProviderError> {
        let details = Some(Details::Subscriptions(self.subscriptions().await?));
        Ok(Statement { details, ..Statement::new(Provider::Hostinger, None, period, (Vec::new(), Vec::new())) })
    }

    pub async fn subscriptions(&self) -> Result<Vec<Subscription>, ProviderError> { self.client.get(["billing", "v1", "subscriptions"], &[]).await }

    pub async fn set_renewal(&self, subscription: &str, enabled: bool) -> Result<Subscription, ProviderError> {
        let (method, action) = if enabled { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let request = self.client.request(method, ["billing", "v1", "subscriptions", subscription, "auto-renewal", action])?;
        let (_, updated) = self.client.write::<Subscription>(request).await?;
        (updated.id == subscription && updated.is_auto_renewed == Some(enabled))
            .then_some(updated)
            .ok_or_else(|| ProviderError::sdk(Provider::Hostinger, "change the subscription renewal")(format!("the response did not confirm renewal state for {subscription}")).unconfirmed())
    }
}

#[serde_as]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Subscription {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<String>,
    pub billing_period: Option<u32>,
    pub billing_period_unit: Option<String>,
    pub currency_code: Option<String>,
    pub total_price: Option<i64>,
    pub renewal_price: Option<i64>,
    pub is_auto_renewed: Option<bool>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub created_at: Option<Timestamp>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub expires_at: Option<Timestamp>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub next_billing_at: Option<Timestamp>,
    pub upgrade_prices: Option<Vec<UpgradePrice>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UpgradePrice {
    pub item_price_id: Option<String>,
    pub price: Option<i64>,
}
