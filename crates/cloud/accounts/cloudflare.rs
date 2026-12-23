use core::num::NonZero;

use futures::{TryStreamExt, stream};
use itertools::Itertools;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::errors::ProviderError;
use crate::http;
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: &str = "https://api.cloudflare.com/client/v4/";

const PROVIDER: Provider = Provider::Cloudflare;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    authorization: HeaderValue,
}

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { Ok(Self { http: http::client()?, authorization: http::bearer(PROVIDER, token)? }) }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> {
        let mut url = Url::parse(ENDPOINT).map_err(ProviderError::sdk(PROVIDER, "address the Cloudflare API"))?;
        url.path_segments_mut().map_err(|()| ProviderError::sdk(PROVIDER, "form the API path")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
        Ok(self.http.request(method, url).header(AUTHORIZATION, self.authorization.clone()))
    }

    pub async fn read<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        answered(request).await.map(|(value, _)| value)
    }

    pub async fn write<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        answered(request).await.map(|(value, _)| value).map_err(ProviderError::mutation)
    }

    pub async fn list<T>(&self, request: impl Fn(u64) -> Result<RequestBuilder, ProviderError>) -> Result<Vec<T>, ProviderError>
    where T: DeserializeOwned {
        stream::try_unfold(Some(1_u64), async |page| match page {
            None => Ok::<_, ProviderError>(None),
            Some(page) => {
                let (rows, pagination) = answered::<Vec<T>>(request(page)?).await?;
                let next = pagination.filter(|info| info.has_more(page, rows.len())).and_then(|_| page.checked_add(1));
                Ok(Some((stream::iter(rows.into_iter().map(Ok)), next)))
            }
        })
        .try_flatten()
        .try_collect()
        .await
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
    result_info: Option<Pagination>,
    #[serde(default)]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn answered<T>(request: RequestBuilder) -> Result<(T, Option<Pagination>), ProviderError>
where T: DeserializeOwned {
    let response = http::send(PROVIDER, request).await?;
    match (response.status.is_success(), http::parse::<Envelope<T>>(&response.body)) {
        (true, Ok(Envelope { success: true, result: Some(value), result_info, .. })) => Ok((value, result_info)),
        (_, Ok(envelope)) => {
            let problems = envelope.errors.into_iter().flatten().map(|problem| match problem.code {
                Some(code) => format!("{code}: {}", problem.message),
                None => problem.message,
            });
            match problems.collect_vec().as_slice() {
                [] => Err(response.refused()),
                problems => Err(ProviderError::Answered { call: response.call, status: response.status, body: problems.join(", ") }),
            }
        }
        (true, Err(source)) => Err(ProviderError::Undecoded { call: response.call, source }),
        (false, Err(_)) => Err(response.refused()),
    }
}
