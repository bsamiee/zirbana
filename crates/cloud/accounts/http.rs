use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::OnceLock;

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::{Stream, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{ClientBuilder, Method, Request, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_path_to_error::Track;

use crate::errors::{Call, ProviderError};
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    provider: Provider,
    http: reqwest::Client,
    endpoint: Url,
    authorization: Option<HeaderValue>,
}

impl Client {
    pub fn new(provider: Provider, http: reqwest::Client, endpoint: Url) -> Result<Self, ProviderError> {
        (!endpoint.cannot_be_a_base() && endpoint.has_host()).ok_or_else(|| provider.refuse(&endpoint, "the API needs a hierarchical URL"))?;
        Ok(Self { provider, http, endpoint, authorization: None })
    }

    pub fn hosted(provider: Provider, endpoint: &str) -> Result<Self, ProviderError> { Self::new(provider, client()?, Url::parse(endpoint).map_err(ProviderError::sdk(provider, "address the API"))?) }

    pub fn authorized(self, scheme: &str, token: &str) -> Result<Self, ProviderError> {
        let mut authorization = HeaderValue::from_str(&format!("{scheme} {token}")).map_err(ProviderError::sdk(self.provider, "encode API authentication"))?;
        authorization.set_sensitive(true);
        Ok(Self { authorization: Some(authorization), ..self })
    }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> {
        let unusable = || self.provider.refuse(&self.endpoint, "a path segment names no resource of the API");
        let mut url = self.endpoint.clone();
        let segments = path.into_iter().map(|segment| (!matches!(segment, "" | "." | "..")).then_some(segment).ok_or_else(unusable)).collect::<Result<Vec<_>, _>>()?;
        url.path_segments_mut().map_err(|()| unusable())?.pop_if_empty().extend(segments);
        Ok(self.at(method, url))
    }

    fn at(&self, method: Method, url: Url) -> RequestBuilder {
        let request = self.http.request(method, url);
        match &self.authorization {
            Some(authorization) => request.header(AUTHORIZATION, authorization.clone()),
            None => request,
        }
    }

    pub async fn send(&self, request: RequestBuilder) -> Result<Response, ProviderError> { send(self.provider, request).await }

    pub async fn get<'path, T>(&self, path: impl IntoIterator<Item = &'path str>, query: &[(&str, &str)]) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        read(self.provider, self.request(Method::GET, path)?.query(query)).await
    }

    pub async fn find<'path, T>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        match self.send(self.request(Method::GET, path)?).await? {
            response if response.status == StatusCode::NOT_FOUND => Ok(None),
            response => response.decode().map(Some),
        }
    }

    pub async fn write<'path, T>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.send(self.request(method, path)?.json(body)).await.and_then(Response::decode).map_err(ProviderError::mutation)
    }

    pub async fn submit<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: Option<&impl Serialize>) -> Result<(), ProviderError> {
        let request = self.request(method, path)?;
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        self.send(request).await.and_then(Response::accepted).map_err(ProviderError::mutation)
    }

    pub async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), ProviderError> {
        match self.send(self.request(Method::DELETE, path)?).await {
            Ok(response) if response.status == StatusCode::NOT_FOUND => Ok(()),
            answered => answered.and_then(Response::accepted).map_err(ProviderError::mutation),
        }
    }

    pub fn follow<T>(&self, mut first: Url, next: fn(&mut T) -> Option<String>) -> impl Stream<Item = Result<T, ProviderError>> + '_
    where T: DeserializeOwned + 'static {
        first.set_fragment(None);
        let origin = first.origin() == self.endpoint.origin() && first.username().is_empty() && first.password().is_none();
        let first = origin.then_some(first).ok_or_else(|| self.provider.refuse(&self.endpoint, "the first page is outside the API endpoint"));
        stream::iter([first]).map_ok(move |first| pages(self.provider, first, move |url| self.read_page(url, next))).try_flatten()
    }

    async fn read_page<T>(&self, url: Url, next: fn(&mut T) -> Option<String>) -> Result<(T, Result<Option<Url>, ProviderError>), ProviderError>
    where T: DeserializeOwned {
        let address = url.clone();
        let mut page = read(self.provider, self.at(Method::GET, url)).await?;
        let next = next(&mut page).map(|link| continuation(self.provider, &address, &link, str::eq)).transpose().map(Option::flatten);
        Ok((page, next))
    }
}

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

    pub fn accepted(self) -> Result<(), ProviderError> { if self.status.is_success() { Ok(()) } else { Err(self.refused()) } }

    pub(crate) fn refused(self) -> ProviderError {
        let after = retry_after(|name| self.headers.get(name)?.to_str().ok());
        ProviderError::Answered { call: self.call, status: self.status, after, body: String::from_utf8_lossy(&self.body).into_owned() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn builder() -> ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_mins(1))
        .retry(reqwest::retry::never())
}

pub fn client() -> Result<reqwest::Client, ProviderError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_try_init(|| builder().https_only(true).build().map_err(ProviderError::Client)).cloned()
}

pub async fn read<T>(provider: Provider, request: RequestBuilder) -> Result<T, ProviderError>
where T: DeserializeOwned {
    send(provider, request).await?.decode()
}

pub fn parse<'body, T>(body: &'body [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'body> {
    let mut json = serde_json::Deserializer::from_slice(body);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

async fn send(provider: Provider, request: RequestBuilder) -> Result<Response, ProviderError> {
    let (client, built) = request.build_split();
    let built = built.map_err(ProviderError::sdk(provider, "build the request"))?;
    let call = Call { provider, endpoint: Box::new(built.url().clone()) };
    let repeats: fn(&Failure) -> bool = match *built.method() {
        Method::GET | Method::HEAD if built.body().is_none() => |failure| match failure {
            Failure::Response(response) => response.status != StatusCode::NOT_IMPLEMENTED,
            Failure::Exchange(error) => error.is_connect() || error.is_timeout() || error.is_body(),
            Failure::Uncloneable => false,
        },
        _ => |failure| matches!(failure, Failure::Response(response) if response.status == StatusCode::TOO_MANY_REQUESTS),
    };
    retried(&client, built, &call, repeats).await.map_err(|source| ProviderError::Exchange { call, source })
}

enum Failure {
    Response(Response),
    Exchange(reqwest::Error),
    Uncloneable,
}

async fn received(client: &reqwest::Client, request: Request, call: &Call) -> Result<Response, reqwest::Error> {
    let mut response = client.execute(request).await?;
    let status = response.status();
    let headers = core::mem::take(response.headers_mut());
    let body = response.bytes().await?;
    Ok(Response { call: call.clone(), status, headers, body })
}

async fn retried(client: &reqwest::Client, request: Request, call: &Call, repeats: fn(&Failure) -> bool) -> Result<Response, reqwest::Error> {
    let answered = (async || {
        let request = request.try_clone().ok_or(Failure::Uncloneable)?;
        match received(client, request, call).await.map_err(Failure::Exchange)? {
            response if response.status.is_server_error() || matches!(response.status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS) => Err(Failure::Response(response)),
            response => Ok(response),
        }
    })
    .retry(ExponentialBuilder::default().with_jitter())
    .when(repeats)
    .adjust(|failure, proposed| match failure {
        Failure::Response(response) =>
            proposed.and_then(|delay| retry_after(|name| response.headers.get(name)?.to_str().ok()).map_or(Some(delay), |wait| (wait <= Duration::from_mins(1)).then_some(wait))),
        Failure::Exchange(_) | Failure::Uncloneable => proposed,
    })
    .await;
    match answered {
        Ok(response) | Err(Failure::Response(response)) => Ok(response),
        Err(Failure::Exchange(error)) => Err(error),
        Err(Failure::Uncloneable) => received(client, request, call).await,
    }
}

pub(crate) fn retry_after<'header>(text: impl Fn(&'static str) -> Option<&'header str>) -> Option<Duration> {
    let date = |value: &str| Some(Timestamp::try_from(httpdate::parse_http_date(value).ok()?).ok()?.duration_since(Timestamp::now()).try_into().unwrap_or_default());
    let milliseconds = ["x-ms-retry-after-ms", "retry-after-ms"].into_iter().find_map(|name| text(name)?.parse().ok()).map(Duration::from_millis);
    let seconds = || ["retry-after", "x-ms-ratelimit-microsoft.costmanagement-qpu-retry-after"].into_iter().find_map(|name| text(name)?.parse().ok()).map(Duration::from_secs);
    milliseconds.or_else(seconds).or_else(|| date(text("retry-after")?))
}

// --- [PAGES]

pub fn pages<'read, Cursor, Page, Fetch>(provider: Provider, first: Cursor, request: impl FnMut(Cursor) -> Fetch + 'read) -> impl Stream<Item = Result<Page, ProviderError>> + 'read
where
    Cursor: Clone + Ord + 'read,
    Page: 'read,
    Fetch: Future<Output = Result<(Page, Result<Option<Cursor>, ProviderError>), ProviderError>> + 'read,
{
    stream::try_unfold((Ok(Some(first)), BTreeSet::new(), (provider, request)), async |(cursor, mut seen, (target, mut read))| match cursor? {
        None => Ok(None),
        Some(cursor) => {
            seen.insert(cursor.clone()).then_some(()).ok_or_else(|| ProviderError::sdk(target, "read the next page")("the provider repeated a page"))?;
            let (page, next) = read(cursor).await?;
            Ok(Some((page, (next, seen, (target, read)))))
        }
    })
}

pub async fn gather<T>(rows: impl Stream<Item = Result<T, ProviderError>>) -> (Vec<T>, Option<ProviderError>) {
    let mut held = Vec::new();
    let read = rows.map_ok(|row| held.push(row)).try_collect::<()>().await;
    (held, read.err())
}

pub fn continuation(provider: Provider, current: &Url, link: &str, same_path: impl FnOnce(&str, &str) -> bool) -> Result<Option<Url>, ProviderError> {
    let refused = ProviderError::sdk(provider, "follow a pagination link");
    match link.trim() {
        "" => Ok(None),
        link => {
            let mut next = current.join(link).map_err(|error| refused(error.to_string()))?;
            next.set_fragment(None);
            (next.origin() == current.origin() && next.username().is_empty() && next.password().is_none() && same_path(current.path(), next.path()))
                .then_some(Some(next))
                .ok_or_else(|| refused(format!("{link} leaves {current}")))
        }
    }
}
