use core::num::NonZero;

use derive_more::Deref;
use iso_currency::Currency;
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::errors::ProviderError;
use crate::http::{self, Protocol, Response};
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

pub const PROVIDER: Provider = Provider::Hostinger;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deref)]
pub struct Client(http::Client);

impl Client {
    const SUBSCRIPTIONS: [&str; 3] = ["billing", "v1", "subscriptions"];

    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://developers.hostinger.com/api/")?.authorized("Bearer", token).map(Self::from) }

    pub async fn subscriptions(&self) -> Result<Vec<Subscription>, ProviderError> { self.get(Self::SUBSCRIPTIONS, &[]).await }
    pub async fn subscription(&self, id: &str) -> Result<Option<Subscription>, ProviderError> { Ok(self.subscriptions().await?.into_iter().find(|subscription| subscription.id == id)) }

    pub async fn set_renewal(&self, subscription: &str, renews: bool) -> Result<Subscription, ProviderError> {
        let (method, state) = if renews { (Method::PATCH, "enable") } else { (Method::DELETE, "disable") };
        let changed = self.send(self.request(method, Self::SUBSCRIPTIONS.into_iter().chain([subscription, "auto-renewal", state]))?).await;
        match changed.and_then(|answer| answer.decode().map_err(ProviderError::mutation)) {
            Err(error) => self.subscription(subscription).await.ok().flatten().filter(|current| current.is_auto_renewed == Some(renews)).ok_or(error),
            renewal => renewal,
        }
    }
}

impl From<http::Client> for Client {
    fn from(api: http::Client) -> Self { Self(api.with_protocol(Protocol { open, .. })) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct MinorUnits(i64);

impl MinorUnits {
    pub fn in_currency(self, code: &str) -> Option<Decimal> { Some(Decimal::new(self.0, Currency::from_code(code)?.exponent()?.into())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Subscription {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<SubscriptionStatus>,
    pub billing_period: Option<u32>,
    pub billing_period_unit: Option<String>,
    pub currency_code: Option<String>,
    pub total_price: Option<MinorUnits>,
    pub renewal_price: Option<MinorUnits>,
    pub is_auto_renewed: Option<bool>,
    pub created_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
    pub next_billing_at: Option<Timestamp>,
    pub upgrade_prices: Option<Vec<UpgradePrice>>,
}

impl Subscription {
    pub fn amount(&self, price: Option<MinorUnits>) -> Option<Decimal> { price?.in_currency(self.currency_code.as_deref()?) }

    pub fn is_ending(&self) -> bool {
        self.is_auto_renewed == Some(false) || matches!(self.status, Some(SubscriptionStatus::Cancelled | SubscriptionStatus::NotRenewing | SubscriptionStatus::Transferred))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display)]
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UpgradePrice {
    pub item_price_id: Option<String>,
    pub price: Option<MinorUnits>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn open(answer: Response) -> Result<Response, ProviderError> {
    #[derive(Deserialize)]
    struct Page<'body> {
        #[serde(borrow)]
        data: &'body RawValue,
        meta: Pagination,
    }
    #[derive(Deserialize)]
    struct Pagination {
        per_page: NonZero<u64>,
        total: u64,
    }
    let answer = answer.accepted()?;
    let Ok(Page { data, meta: Pagination { per_page, total } }) = answer.decode() else { return Ok(answer) };
    let next = answer.call.next_page(total.div_ceil(per_page.get()));
    Ok(Response { body: answer.body.slice_ref(data.get().as_bytes()), next, total: Some(total), ..answer })
}
