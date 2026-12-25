use core::num::NonZero;

use derive_more::{Deref, From};
use futures::{TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use uuid::Uuid;

use crate::errors::{ProviderError, present};
use crate::http::{self, Response};
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deref, From)]
pub struct Client(http::Client);

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub id: Uuid,
    pub name: String,
}

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(Provider::Cloudflare, "https://api.cloudflare.com/client/v4/")?.authorized("Bearer", token).map(Self) }

    pub async fn accounts(&self) -> Result<Vec<Account>, ProviderError> { self.list(|| self.request(Method::GET, ["accounts"])).await }

    pub async fn read<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        let (response, envelope) = self.answered(request).await?;
        envelope.result.ok_or_else(|| response.refused())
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
        http::pages(Provider::Cloudflare, 1_u64, async |page| {
            let (response, Envelope { result, result_info, .. }) = self.answered::<Vec<T>>(request()?.query(&[("page", page)])).await?;
            let rows = result.ok_or_else(|| response.refused())?;
            let next = result_info.and_then(|info| info.next(page, rows.len()));
            Ok((rows, Ok(next)))
        })
        .map_ok(|rows| stream::iter(rows.into_iter().map(Ok)))
        .try_flatten()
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
                let body = problems.into_iter().map(|Problem { code, message }| code.map_or_else(|| message.clone(), |code| format!("{code}: {message}"))).join(", ");
                Err(ProviderError::Answered { after: response.retry_after(), call: response.call, status: response.status, body })
            }
            _ => Err(response.refused()),
        }
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
    result_info: Option<Pagination>,
    errors: Option<Vec<Problem>>,
}

#[derive(Deserialize)]
struct Pagination {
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
}
