use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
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
        let mut url = Url::parse(ENDPOINT).map_err(ProviderError::sdk(PROVIDER, "address the Hostinger API"))?;
        url.path_segments_mut().map_err(|()| ProviderError::sdk(PROVIDER, "form the API path")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
        Ok(self.http.request(method, url).header(AUTHORIZATION, self.authorization.clone()))
    }

    pub async fn get<'path, T>(&self, path: impl IntoIterator<Item = &'path str>, query: &[(&str, &str)]) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        http::read(PROVIDER, self.request(Method::GET, path)?.query(query)).await
    }

    pub async fn find<'path, T>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        match http::read(PROVIDER, self.request(Method::GET, path)?).await {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn write<T>(&self, request: RequestBuilder) -> Result<(StatusCode, T), ProviderError>
    where T: DeserializeOwned {
        http::write(PROVIDER, request).await
    }
}
