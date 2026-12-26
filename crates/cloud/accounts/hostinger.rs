use derive_more::{Deref, From};
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer, Serialize};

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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct Subscription {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<String>,
    pub billing_period: Option<u32>,
    pub billing_period_unit: Option<String>,
    pub currency_code: Option<String>,
    #[serde(default, deserialize_with = "cents")]
    pub total_price: Option<Decimal>,
    #[serde(default, deserialize_with = "cents")]
    pub renewal_price: Option<Decimal>,
    pub is_auto_renewed: Option<bool>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub expires_at: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub next_billing_at: Option<Timestamp>,
    pub upgrade_prices: Option<Vec<UpgradePrice>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct UpgradePrice {
    pub item_price_id: Option<String>,
    #[serde(default, deserialize_with = "cents")]
    pub price: Option<Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn cents<'wire, D>(amount: D) -> Result<Option<Decimal>, D::Error>
where D: Deserializer<'wire> {
    Option::<i64>::deserialize(amount).map(|amount| amount.map(|cents| Decimal::new(cents, 2)))
}
