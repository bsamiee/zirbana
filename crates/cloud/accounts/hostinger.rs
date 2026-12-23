use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;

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
}
