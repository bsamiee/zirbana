use core::fmt::Display;
use core::num::NonZero;

use futures::{TryStreamExt, stream};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::errors::ProviderError;
use crate::http;
use crate::provider::{Progress, Provider};

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: &str = "https://api.digitalocean.com/v2/";

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    authorization: HeaderValue,
}

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { Ok(Self { http: http::client()?, authorization: http::bearer(PROVIDER, token)? }) }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> {
        Ok(self.http.request(method, endpoint(path)?).header(AUTHORIZATION, self.authorization.clone()))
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

    pub async fn list<'path, 'query, T, Item>(
        &self,
        path: impl IntoIterator<Item = &'path str>,
        query: impl IntoIterator<Item = (&'query str, &'query str)>,
        items: impl Fn(T) -> Vec<Item>,
    ) -> Result<Vec<Item>, ProviderError>
    where
        T: DeserializeOwned,
    {
        let mut url = endpoint(path)?;
        url.query_pairs_mut().extend_pairs(query).append_pair("per_page", "200");
        http::pages(PROVIDER, &self.http, Some(&self.authorization), url, |page: &mut Page<T>| page.links.as_mut()?.pages.as_mut()?.next.take().filter(|link| !link.is_empty()))
            .map_ok(|page| stream::iter(items(page.data).into_iter().map(Ok)))
            .try_flatten()
            .try_collect()
            .await
    }

    pub async fn write<'path, T>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        http::write(PROVIDER, self.request(method, path)?.json(body)).await.map(|(_, value)| value)
    }

    pub async fn submit<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: Option<&impl Serialize>) -> Result<(), ProviderError> {
        let request = self.request(method.clone(), path)?;
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        match http::send(PROVIDER, request).await.map_err(ProviderError::mutation)? {
            response if response.status.is_success() || method == Method::DELETE && response.status == StatusCode::NOT_FOUND => Ok(()),
            response => Err(response.refused().mutation()),
        }
    }

    pub async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), ProviderError> { self.submit(Method::DELETE, path, None::<&()>).await }

    pub async fn account(&self) -> Result<Account, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            account: Account,
        }
        self.get::<Answer>(["account"], &[]).await.map(|answer| answer.account)
    }

    pub async fn action(&self, action: ActionId) -> Result<Progress, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            action: Action,
        }
        match self.find::<Answer>(["actions", &action.id.to_string()]).await? {
            None => Ok(Progress::Expired),
            Some(found) if found.action.id == action.id => found.action.progress(),
            Some(_) => Err(omitted("observe the action", format_args!("action {}", action.id))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionId {
    pub id: NonZero<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Action {
    pub id: NonZero<u64>,
    pub status: String,
}

impl Action {
    pub fn progress(&self) -> Result<Progress, ProviderError> {
        match self.status.as_str() {
            "in-progress" => Ok(Progress::Pending),
            "completed" => Ok(Progress::Finished),
            "errored" => Err(ProviderError::sdk(PROVIDER, "complete the action")(format!("action {} failed", self.id))),
            state => Err(ProviderError::sdk(PROVIDER, "read action status")(format!("action {} reported {state}", self.id))),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub status: String,
    team: Option<Team>,
}

impl Account {
    #[must_use]
    pub fn team(&self) -> Option<&str> { self.team.as_ref()?.uuid.as_deref().filter(|id| !id.is_empty()) }
}

#[derive(Debug, Clone, Deserialize)]
struct Team {
    uuid: Option<String>,
}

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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn endpoint<'path>(path: impl IntoIterator<Item = &'path str>) -> Result<Url, ProviderError> {
    let mut url = Url::parse(ENDPOINT).map_err(ProviderError::sdk(PROVIDER, "address the DigitalOcean API"))?;
    url.path_segments_mut().map_err(|()| ProviderError::sdk(PROVIDER, "form the API path")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
    Ok(url)
}

pub fn omitted(operation: &'static str, field: impl Display) -> ProviderError { ProviderError::sdk(PROVIDER, operation)(format!("the provider omitted {field}")) }
