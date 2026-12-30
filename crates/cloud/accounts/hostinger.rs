use derive_more::{Deref, From};
use iso_currency::Currency;
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::errors::ProviderError;
use crate::http::{self, Response};
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

const SUBSCRIPTIONS: [&str; 3] = ["billing", "v1", "subscriptions"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deref, From)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(Provider::Hostinger, "https://developers.hostinger.com/api/")?.authorized("Bearer", token).map(Self) }

    pub async fn subscriptions(&self) -> Result<Vec<Subscription>, ProviderError> {
        self.get::<Vec<Subscription<MinorUnits>>>(SUBSCRIPTIONS, &[]).await.map(|listed| listed.into_iter().map(Subscription::in_major_units).collect())
    }

    pub async fn subscription(&self, id: &str) -> Result<Option<Subscription>, ProviderError> { Ok(self.subscriptions().await?.into_iter().find(|subscription| subscription.id == id)) }

    pub async fn set_renewal(&self, subscription: &str, renews: bool) -> Result<Subscription, ProviderError> {
        let (method, state) = if renews { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let request = self.request(method, SUBSCRIPTIONS.into_iter().chain([subscription, "auto-renewal", state]))?;
        match self.send(request).await.and_then(Response::decode::<Subscription<MinorUnits>>).map_err(ProviderError::mutation) {
            Err(error) => self.subscription(subscription).await.ok().flatten().filter(|current| current.is_auto_renewed == Some(renews)).ok_or(error),
            Ok(renewal) => Ok(renewal.in_major_units()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct MinorUnits(i64);

impl MinorUnits {
    #[must_use]
    pub fn in_currency(self, code: &str) -> Option<Decimal> { Some(Decimal::new(self.0, Currency::from_code(code)?.exponent()?.into())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all(serialize = "camelCase"), bound(deserialize = "Amount: Deserialize<'de> + From<MinorUnits>"))]
#[schemars(rename = "Subscription")]
pub struct Subscription<Amount = Decimal> {
    pub id: String,
    pub name: Option<String>,
    #[schemars(with = "Option<String>")]
    pub status: Option<SubscriptionStatus>,
    pub billing_period: Option<u32>,
    pub billing_period_unit: Option<String>,
    pub currency_code: Option<String>,
    pub total_price: Option<Amount>,
    pub renewal_price: Option<Amount>,
    pub is_auto_renewed: Option<bool>,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub expires_at: Option<Timestamp>,
    #[schemars(with = "Option<String>")]
    pub next_billing_at: Option<Timestamp>,
    pub upgrade_prices: Option<Vec<UpgradePrice<Amount>>>,
}

impl Subscription<MinorUnits> {
    fn in_major_units(self) -> Subscription {
        let amount = |units: Option<MinorUnits>| units?.in_currency(self.currency_code.as_deref()?);
        let upgrade_prices = self.upgrade_prices.map(|prices| prices.into_iter().map(|UpgradePrice { item_price_id, price }| UpgradePrice { item_price_id, price: amount(price) }).collect());
        Subscription { total_price: amount(self.total_price), renewal_price: amount(self.renewal_price), upgrade_prices, ..self }
    }
}

impl Subscription {
    #[must_use]
    pub fn is_ending(&self) -> bool {
        self.is_auto_renewed == Some(false) || matches!(self.status, Some(SubscriptionStatus::Cancelled | SubscriptionStatus::NotRenewing | SubscriptionStatus::Transferred))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "snake_case")]
#[display(rename_all = "snake_case")]
pub enum SubscriptionStatus {
    Active,
    Cancelled,
    Future,
    InTrial,
    NotRenewing,
    Paused,
    Transferred,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all(serialize = "camelCase"))]
#[schemars(rename = "UpgradePrice")]
pub struct UpgradePrice<Amount = Decimal> {
    pub item_price_id: Option<String>,
    pub price: Option<Amount>,
}
