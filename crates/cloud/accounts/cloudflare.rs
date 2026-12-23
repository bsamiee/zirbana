use core::num::NonZero;

use futures::{TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::errors::ProviderError;
use crate::http;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(Provider::Cloudflare, "https://api.cloudflare.com/client/v4/")?.authorized("Bearer", token).map(Self) }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> { self.0.request(method, path) }

    pub async fn read<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.answered(request).await.map(|(value, _)| value)
    }

    pub async fn write<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.read(request).await.map_err(ProviderError::mutation)
    }

    pub async fn list<T>(&self, request: impl Fn() -> Result<RequestBuilder, ProviderError>) -> Result<Vec<T>, ProviderError>
    where T: DeserializeOwned {
        http::pages(Provider::Cloudflare, 1_u64, async |page| {
            let (rows, pagination) = self.answered::<Vec<T>>(request()?.query(&[("page", page)])).await?;
            let next = pagination.is_some_and(|info| info.has_more(page, rows.len())).then_some(page + 1);
            Ok((stream::iter(rows.into_iter().map(Ok)), next))
        })
        .try_flatten()
        .try_collect()
        .await
    }

    async fn answered<T>(&self, request: RequestBuilder) -> Result<(T, Option<Pagination>), ProviderError>
    where T: DeserializeOwned {
        let response = self.0.send(request).await?;
        match (response.status.is_success(), http::parse::<Envelope<T>>(&response.body)) {
            (true, Ok(Envelope { success: true, result: Some(value), result_info, .. })) => Ok((value, result_info)),
            (true, Err(source)) => Err(ProviderError::Undecoded { call: response.call, source }),
            (_, Ok(Envelope { errors: Some(problems), .. })) if !problems.is_empty() => {
                let body = problems.into_iter().map(|Problem { code, message }| code.map_or_else(|| message.clone(), |code| format!("{code}: {message}"))).join(", ");
                Err(ProviderError::Answered { call: response.call, status: response.status, body })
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
    fn has_more(&self, page: u64, received: usize) -> bool {
        self.total_pages.map_or_else(
            || self.per_page.is_some_and(|size| size.get() <= received as u64 && self.total_count.is_none_or(|total| page < total.div_ceil(size.get()))),
            |last| received > 0 && page < last,
        )
    }
}

#[derive(Deserialize)]
struct Problem {
    code: Option<u64>,
    message: String,
}
