use core::{fmt, num::NonZero};

use async_trait::async_trait;
use derive_more::{Deref, Display, From};
use futures::TryStreamExt;
use itertools::Itertools;
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};

use crate::errors::{ProviderError, present};
use crate::http::{self, Response};
use crate::{provider::Provider, supplier::Scope};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Deref, From)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.cloudflare.com/client/v4/")?.authorized("Bearer", token).map(Self) }

    pub async fn read<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.page(request).await.map(|(result, _)| result)
    }

    pub async fn page<T>(&self, request: RequestBuilder) -> Result<(T, Option<String>), ProviderError>
    where T: DeserializeOwned {
        let (response, Envelope { result, result_info, .. }) = self.answered(request).await?;
        let next = result_info.and_then(|info| info.cursor).filter(|cursor| !cursor.is_empty());
        result.map(|result| (result, next)).ok_or_else(|| response.refused())
    }

    pub async fn find<'path, T>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        present(self.read(self.request(Method::GET, path)?).await)
    }

    pub async fn write<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.read(request).await.map_err(ProviderError::mutation)
    }

    pub async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), ProviderError> {
        present(self.answered::<IgnoredAny>(self.request(Method::DELETE, path)?).await.map_err(ProviderError::mutation)).map(drop)
    }

    pub async fn list<T>(&self, request: impl Fn() -> Result<RequestBuilder, ProviderError>) -> Result<Vec<T>, ProviderError>
    where T: DeserializeOwned {
        http::pages(PROVIDER, 1_u64, async |page| {
            let (response, Envelope { result, result_info, .. }) = self.answered::<Vec<T>>(request()?.query(&[("page", page)])).await?;
            let rows = result.ok_or_else(|| response.refused())?;
            let next = result_info.and_then(|info| info.next(page, rows.len()));
            Ok((rows, Ok(next)))
        })
        .try_collect()
        .await
    }

    async fn answered<T>(&self, request: RequestBuilder) -> Result<(Response, Envelope<T>), ProviderError>
    where T: DeserializeOwned {
        let response = self.0.send(request).await?;
        match (response.status.is_success(), http::parse::<Envelope<T>>(&response.body)) {
            (true, Ok(envelope @ Envelope { success: true, .. })) => Ok((response, envelope)),
            (true, Err(source)) => Err(ProviderError::Undecoded { call: response.call, source }),
            (_, Ok(Envelope { errors: Some(problems), .. })) if !problems.is_empty() => {
                let (codes, body) = (problems.iter().flat_map(Problem::codes).collect(), problems.iter().format(", ").to_string());
                Err(ProviderError::Answered { after: response.retry_after(), call: response.call, status: response.status, codes, body })
            }
            _ => Err(response.refused()),
        }
    }
}

// --- [ANSWERS]

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
    result_info: Option<Pagination>,
    errors: Option<Vec<Problem>>,
}

#[derive(Deserialize)]
struct Pagination {
    cursor: Option<String>,
    total_pages: Option<u64>,
    per_page: Option<NonZero<u64>>,
    total_count: Option<u64>,
}

impl Pagination {
    fn next(&self, page: u64, received: usize) -> Option<u64> {
        let last = self.total_pages.or_else(|| self.total_count.zip(self.per_page).map(|(total, size)| total.div_ceil(size.get())));
        let more = last.map_or_else(|| self.per_page.is_some_and(|size| size.get() <= received as u64), |last| page < last);
        more.then(|| page + 1)
    }
}

#[derive(Deserialize)]
struct Problem {
    code: Option<u64>,
    message: String,
    #[serde(default)]
    error_chain: Vec<Self>,
}

impl Problem {
    fn codes(&self) -> Vec<u64> { self.code.into_iter().chain(self.error_chain.iter().flat_map(Self::codes)).collect() }
}

impl fmt::Display for Problem {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.code.iter().try_for_each(|code| write!(line, "{code}: "))?;
        line.write_str(&self.message)?;
        match self.error_chain.as_slice() {
            [] => Ok(()),
            causes => write!(line, " ({})", causes.iter().format(", ")),
        }
    }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone)]
pub struct Account {
    pub client: Client,
    pub id: Option<String>,
}

#[derive(Clone, Deserialize, Display)]
#[display("{name} ({id})")]
struct AccountSummary {
    id: String,
    name: String,
}

impl Account {
    pub async fn id(&self) -> Result<String, ProviderError> {
        match self.account().await? {
            Some(id) => Ok(id),
            None => {
                let accounts = self.accounts().await?;
                Err(PROVIDER.refuse(format_args!("the accounts [{}] of the token", accounts.iter().format(", ")), "the request needs one. State its ID"))
            }
        }
    }

    pub async fn at<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Client, ProviderError> { self.client.at(["accounts", &self.id().await?])?.at(path).map(Client) }

    async fn accounts(&self) -> Result<Vec<AccountSummary>, ProviderError> {
        self.client.cache.get("accounts", async || self.client.list(|| self.client.request(Method::GET, ["accounts"])).await).await
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> {
        match &self.id {
            Some(id) => Ok(Some(id.clone())),
            None => Ok(self.accounts().await?.into_iter().exactly_one().ok().map(|account| account.id)),
        }
    }

    async fn reaches(&self, account: &str) -> Result<bool, ProviderError> {
        Ok(self.id.as_deref().is_none_or(|selected| selected == account) && self.accounts().await?.iter().any(|listed| listed.id == account))
    }
}
