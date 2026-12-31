use core::{fmt, num::NonZero};

use async_trait::async_trait;
use bytes::Bytes;
use derive_more::{Deref, Display};
use itertools::Itertools;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::value::RawValue;

use crate::errors::{Call, ProviderError};
use crate::http::{self, Protocol, Response, parse};
use crate::{provider::Provider, supplier::Scope};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Deref)]
pub struct Client(http::Client);

impl From<http::Client> for Client {
    fn from(api: http::Client) -> Self { Self(api.with_protocol(Protocol { open, .. })) }
}

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.cloudflare.com/client/v4/")?.authorized("Bearer", token).map(Self::from) }
}

// --- [ANSWERS]

fn open(answer: Response) -> Result<Response, ProviderError> {
    #[derive(Deserialize)]
    struct Envelope<'body> {
        success: bool,
        #[serde(borrow)]
        result: Option<&'body RawValue>,
        result_info: Option<Pagination>,
        errors: Option<Vec<Problem>>,
    }
    match (answer.status.is_success(), answer.decode()) {
        (true, Ok(Envelope { success: true, result, result_info, .. })) => {
            let next = result_info.and_then(|info| info.next(&answer.call, result));
            Ok(Response { body: result.map_or(Bytes::from_static(b"null"), |result| answer.body.slice_ref(result.get().as_bytes())), next, ..answer })
        }
        (true, Err(undecoded)) => Err(undecoded),
        (_, Ok(Envelope { errors: Some(problems), .. })) if !problems.is_empty() => {
            let (codes, body) = (problems.iter().flat_map(Problem::codes).collect(), problems.iter().format(", ").to_string());
            Err(ProviderError::Answered { after: answer.retry_after(), call: answer.call, status: answer.status, codes, body })
        }
        _ => Err(answer.refused()),
    }
}

#[derive(Deserialize)]
struct Pagination {
    cursor: Option<String>,
    total_pages: Option<u64>,
    per_page: Option<NonZero<u64>>,
    total_count: Option<u64>,
}

impl Pagination {
    fn next(self, call: &Call, result: Option<&RawValue>) -> Option<String> {
        let received = || result.and_then(|rows| parse::<Vec<IgnoredAny>>(rows.get().as_bytes()).ok()).map_or(0, |rows| rows.len() as u64);
        let last = self.total_pages.or_else(|| self.total_count.zip(self.per_page).map(|(total, size)| total.div_ceil(size.get())));
        let is_followed = last.map_or_else(|| self.per_page.is_some_and(|size| size.get() <= received()), |last| call.page() < last);
        let cursor = self.cursor.filter(|cursor| !cursor.is_empty()).map(|cursor| call.with("cursor", &cursor));
        cursor.or_else(|| is_followed.then(|| call.next_page()))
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
        match &self.id {
            Some(id) => Ok(id.clone()),
            None => PROVIDER.sole("the accounts of the token", self.accounts().await?, |_| true).map(|account| account.id),
        }
    }

    pub async fn at<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<http::Client, ProviderError> { self.client.at(["accounts", &self.id().await?])?.at(path) }

    async fn accounts(&self) -> Result<Vec<AccountSummary>, ProviderError> { self.client.cache.get("accounts", async || self.client.list(["accounts"], []).await).await }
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
