use core::time::Duration;
use std::collections::{BTreeSet, HashSet};
use std::sync::OnceLock;

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::{Stream, stream};
use jiff::Timestamp;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Method, Request, RequestBuilder, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_path_to_error::Track;

use crate::errors::{Call, ProviderError};
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Response {
    pub call: Call,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Response {
    pub fn decode<T>(self) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        if self.status.is_success() { parse(&self.body).map_err(|source| ProviderError::Undecoded { call: self.call, source }) } else { Err(self.refused()) }
    }

    #[must_use]
    pub(crate) fn refused(self) -> ProviderError { ProviderError::Answered { call: self.call, status: self.status, body: String::from_utf8_lossy(&self.body).into_owned() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLIENTS]

pub(crate) fn builder() -> ClientBuilder { Client::builder().redirect(Policy::none()).connect_timeout(Duration::from_secs(15)).timeout(Duration::from_mins(1)).retry(reqwest::retry::never()) }

pub fn client() -> Result<Client, ProviderError> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_try_init(|| builder().https_only(true).build().map_err(ProviderError::Client)).cloned()
}

pub fn bearer(provider: Provider, token: &str) -> Result<HeaderValue, ProviderError> {
    let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).map_err(ProviderError::sdk(provider, "encode API authentication"))?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

pub fn address<'path>(provider: Provider, endpoint: &str, path: impl IntoIterator<Item = &'path str>) -> Result<Url, ProviderError> {
    let mut url = Url::parse(endpoint).map_err(ProviderError::sdk(provider, "address the API"))?;
    url.path_segments_mut().map_err(|()| ProviderError::sdk(provider, "form the API path")("expected a hierarchical URL"))?.pop_if_empty().extend(path);
    Ok(url)
}

// --- [REQUESTS]

pub async fn send(provider: Provider, request: RequestBuilder) -> Result<Response, ProviderError> {
    let (client, built) = request.build_split();
    let built = built.map_err(|source| ProviderError::Request { provider, source })?;
    let call = Call { provider, endpoint: Box::new(built.url().clone()) };
    match *built.method() {
        Method::GET | Method::HEAD if built.body().is_none() => retried(&client, built, &call).await,
        _ => received(&client, built, &call).await,
    }
    .map_err(|source| ProviderError::Exchange { call, source })
}

pub async fn read<T>(provider: Provider, request: RequestBuilder) -> Result<T, ProviderError>
where T: DeserializeOwned {
    send(provider, request).await?.decode()
}

pub async fn find<T>(provider: Provider, request: RequestBuilder) -> Result<Option<T>, ProviderError>
where T: DeserializeOwned {
    match send(provider, request).await? {
        response if response.status == StatusCode::NOT_FOUND => Ok(None),
        response => response.decode().map(Some),
    }
}

pub async fn write<T>(provider: Provider, request: RequestBuilder) -> Result<(StatusCode, T), ProviderError>
where T: DeserializeOwned {
    let response = send(provider, request).await.map_err(ProviderError::mutation)?;
    let status = response.status;
    response.decode().map(|value| (status, value)).map_err(ProviderError::mutation)
}

pub async fn delete(provider: Provider, request: RequestBuilder) -> Result<(), ProviderError> {
    match send(provider, request).await.map_err(ProviderError::mutation)? {
        response if response.status.is_success() || response.status == StatusCode::NOT_FOUND => Ok(()),
        response => Err(response.refused().mutation()),
    }
}

pub fn parse<'body, T>(body: &'body [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'body> {
    let mut json = serde_json::Deserializer::from_slice(body);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

async fn received(client: &Client, request: Request, call: &Call) -> Result<Response, reqwest::Error> {
    let mut response = client.execute(request).await?;
    let status = response.status();
    let headers = core::mem::take(response.headers_mut());
    let body = response.bytes().await?;
    Ok(Response { call: call.clone(), status, headers, body })
}

async fn retried(client: &Client, request: Request, call: &Call) -> Result<Response, reqwest::Error> {
    enum Failure {
        Response(Response),
        Exchange(reqwest::Error),
        Streaming,
    }

    let answered = (async || {
        let repeated = request.try_clone().ok_or(Failure::Streaming)?;
        let response = received(client, repeated, call).await.map_err(Failure::Exchange)?;
        match response.status {
            StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::BAD_GATEWAY
            | StatusCode::GATEWAY_TIMEOUT => Err(Failure::Response(response)),
            _ => Ok(response),
        }
    })
    .retry(ExponentialBuilder::default().with_jitter())
    .when(|failure| match failure {
        Failure::Response(_) => true,
        Failure::Exchange(error) => error.is_connect() || error.is_timeout() || error.is_body(),
        Failure::Streaming => false,
    })
    .adjust(|failure, proposed| {
        proposed.and_then(|delay| match failure {
            Failure::Response(response) => retry_after(&response.headers).map_or(Some(delay), |wait| (wait <= Duration::from_mins(1)).then_some(wait)),
            Failure::Exchange(_) | Failure::Streaming => Some(delay),
        })
    })
    .await;
    match answered {
        Ok(response) | Err(Failure::Response(response)) => Ok(response),
        Err(Failure::Exchange(error)) => Err(error),
        Err(Failure::Streaming) => received(client, request, call).await,
    }
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let digits = |value: &str| value.bytes().all(|byte| byte.is_ascii_digit()).then(|| value.parse().ok()).flatten();
    headers.get("x-ms-retry-after-ms").and_then(|value| digits(value.to_str().ok()?)).map(Duration::from_millis).or_else(|| {
        let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
        digits(value).map(Duration::from_secs).or_else(|| {
            let date = Timestamp::try_from(httpdate::parse_http_date(value).ok()?).ok()?;
            Some(Duration::try_from(date.duration_since(Timestamp::now())).unwrap_or_default())
        })
    })
}

// --- [PAGES]

pub fn pages<'request, T>(
    provider: Provider,
    client: &'request Client,
    authorization: Option<&'request HeaderValue>,
    mut first: Url,
    next: fn(&mut T) -> Option<String>,
) -> impl Stream<Item = Result<T, ProviderError>> + 'request
where
    T: DeserializeOwned + 'request,
{
    first.set_fragment(None);
    stream::try_unfold((Some(Ok(first)), HashSet::new(), (provider, client, authorization, next)), async |(url, mut seen, context)| {
        let (target, http, credential, next_page) = context;
        let Some(url) = url.transpose()? else { return Ok(None) };
        let request = http.get(url.clone());
        let mut page = read(
            target,
            match credential {
                Some(value) => request.header(AUTHORIZATION, value.clone()),
                None => request,
            },
        )
        .await?;
        let following = next_page(&mut page).map(|link| {
            let mut followed = url.join(&link).map_err(ProviderError::sdk(target, "decode pagination link"))?;
            followed.set_fragment(None);
            (followed.origin() == url.origin()
                && followed.username().is_empty()
                && followed.password().is_none()
                && followed.path() == url.path()
                && seen.insert(url.clone())
                && !seen.contains(&followed))
            .then_some(followed)
            .ok_or_else(|| ProviderError::Pagination { provider: target, endpoint: url })
        });
        Ok(Some((page, (following, seen, context))))
    })
}

pub async fn collect_pages<T, Cursor>(
    provider: Provider,
    first: Cursor,
    mut read: impl AsyncFnMut(Cursor) -> Result<(Vec<Result<T, String>>, Result<Option<Cursor>, String>), ProviderError>,
) -> (Vec<T>, Vec<String>)
where
    Cursor: Clone + Ord,
{
    let mut values = Vec::new();
    let mut warnings = Vec::new();
    let mut seen = BTreeSet::from([first.clone()]);
    let mut cursor = first;
    loop {
        let (rows, next) = match read(cursor).await {
            Ok(page) => page,
            Err(error) => {
                warnings.push(error.to_string());
                break;
            }
        };
        rows.into_iter().for_each(|row| match row {
            Ok(value) => values.push(value),
            Err(error) => warnings.push(error),
        });
        match next {
            Ok(None) => break,
            Ok(Some(next)) if seen.insert(next.clone()) => cursor = next,
            Ok(Some(_)) => {
                warnings.push(format!("{provider} returned a repeated page cursor"));
                break;
            }
            Err(error) => {
                warnings.push(error);
                break;
            }
        }
    }
    (values, warnings)
}
