use derive_more::{Deref, From};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::errors::ProviderError;
use crate::http;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deref, From)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(Provider::Hostinger, "https://developers.hostinger.com/api/")?.authorized("Bearer", token).map(Self) }

    pub async fn subscriptions(&self) -> Result<Vec<Subscription>, ProviderError> { self.get(["billing", "v1", "subscriptions"], &[]).await }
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
