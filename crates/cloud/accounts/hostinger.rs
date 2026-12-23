use jiff::Timestamp;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use crate::errors::ProviderError;
use crate::http;
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: &str = "https://developers.hostinger.com/api/";

const PROVIDER: Provider = Provider::Hostinger;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    authorization: HeaderValue,
}

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { Ok(Self { http: http::client()?, authorization: http::bearer(PROVIDER, token)? }) }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> {
        Ok(self.http.request(method, http::address(PROVIDER, ENDPOINT, path)?).header(AUTHORIZATION, self.authorization.clone()))
    }

    pub async fn get<'path, T>(&self, path: impl IntoIterator<Item = &'path str>, query: &[(&str, &str)]) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        http::read(PROVIDER, self.request(Method::GET, path)?.query(query)).await
    }

    pub async fn find<'path, T>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        http::find(PROVIDER, self.request(Method::GET, path)?).await
    }

    pub async fn write<T>(&self, request: RequestBuilder) -> Result<(StatusCode, T), ProviderError>
    where T: DeserializeOwned {
        http::write(PROVIDER, request).await
    }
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
