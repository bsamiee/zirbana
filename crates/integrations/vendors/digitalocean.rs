use core::fmt::Display;

use futures::{TryStreamExt, stream};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::account::Provider;
use crate::errors::{Call, VendorsError, sdk};
use crate::http::{client, exchange, pages, requested};

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TRANSPORT] -----------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Api {
    client: Client,
    authorization: HeaderValue,
}

impl Api {
    pub(crate) fn new(token: &str) -> Result<Self, VendorsError> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).map_err(sdk(PROVIDER, "encode API authentication"))?;
        authorization.set_sensitive(true);
        Ok(Self { client: client()?, authorization })
    }

    pub(crate) fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, VendorsError> {
        Ok(self.client.request(method, endpoint(path)?).header(AUTHORIZATION, self.authorization.clone()))
    }

    pub(crate) async fn get<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>, query: &[(&str, &str)]) -> Result<T, VendorsError> {
        requested(PROVIDER, self.request(Method::GET, path)?.query(query)).await
    }

    pub(crate) async fn find<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, VendorsError> {
        match requested(PROVIDER, self.request(Method::GET, path)?).await {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn write<'path, T: DeserializeOwned>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, VendorsError> {
        requested(PROVIDER, self.request(method, path)?.json(body)).await.map_err(VendorsError::mutation)
    }

    pub(crate) async fn submit<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: Option<&impl Serialize>) -> Result<(), VendorsError> {
        let url = endpoint(path)?;
        let call = Call::request(PROVIDER, &url);
        let request = self.client.request(method.clone(), url).header(AUTHORIZATION, self.authorization.clone());
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        match exchange(&call, request).await.map_err(VendorsError::mutation)? {
            (status, _) if status.is_success() || method == Method::DELETE && status == StatusCode::NOT_FOUND => Ok(()),
            (status, rejected) => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&rejected).into_owned() }.mutation()),
        }
    }

    pub(crate) async fn remove<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), VendorsError> { self.submit(Method::DELETE, path, None::<&()>).await }

    pub(crate) async fn list<'path, 'query, T: DeserializeOwned, Item>(
        &self,
        path: impl IntoIterator<Item = &'path str>,
        query: impl IntoIterator<Item = (&'query str, &'query str)>,
        items: impl Fn(T) -> Vec<Item>,
    ) -> Result<Vec<Item>, VendorsError> {
        let mut url = endpoint(path)?;
        url.query_pairs_mut().extend_pairs(query).append_pair("per_page", "200");
        pages(PROVIDER, &self.client, Some(&self.authorization), url, |page: &mut Page<T>| page.links.as_mut()?.pages.as_mut()?.next.take().filter(|link| !link.is_empty()))
            .map_ok(|page| stream::iter(items(page.data).into_iter().map(Ok)))
            .try_flatten()
            .try_collect()
            .await
    }

    pub(crate) async fn account(&self) -> Result<Account, VendorsError> {
        #[derive(Deserialize)]
        struct Response {
            account: Account,
        }
        self.get::<Response>(["account"], &[]).await.map(|response| response.account)
    }
}

pub(crate) fn endpoint<'path>(path: impl IntoIterator<Item = &'path str>) -> Result<Url, VendorsError> {
    let mut url = Url::parse("https://api.digitalocean.com/v2/").map_err(sdk(PROVIDER, "address the DigitalOcean API"))?;
    url.path_segments_mut().map_err(|()| sdk(PROVIDER, "form the API path")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
    Ok(url)
}

pub(crate) fn missing(operation: &'static str, field: impl Display) -> VendorsError { sdk(PROVIDER, operation)(format!("the provider omitted {field}")) }

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Page<T> {
    #[serde(flatten)]
    data: T,
    #[serde(default)]
    links: Option<Links>,
}

#[derive(Deserialize)]
struct Links {
    pages: Option<Next>,
}

#[derive(Deserialize)]
struct Next {
    next: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Account {
    pub(crate) status: String,
    team: Option<Team>,
}

impl Account {
    pub(crate) fn team(&self) -> Option<&str> { self.team.as_ref()?.uuid.as_deref().filter(|id| !id.is_empty()) }
}

#[derive(Deserialize)]
struct Team {
    uuid: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Region {
    pub(crate) slug: String,
    pub(crate) available: bool,
    #[serde(default)]
    pub(crate) sizes: Vec<String>,
}
