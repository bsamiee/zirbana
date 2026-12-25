use core::convert::identity;
use core::fmt::Debug;
use core::future::ready;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt, stream};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{ClientBuilder, Method, Request, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_path_to_error::Track;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::errors::{Answer, Call, ProviderError, present};
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

const REFUSAL_BYTES: usize = 4096;

const STREAMED: &str = "a streamed body cannot be sent again";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Grant {
    authorization: HeaderValue,
    until: Option<Instant>,
}

impl Grant {
    pub fn new(provider: Provider, scheme: &str, token: &str, lifetime: Option<Duration>) -> Result<Self, ProviderError> {
        let mut authorization = HeaderValue::from_str([scheme, token].join(" ").trim()).map_err(ProviderError::sdk(provider, "encode API authentication"))?;
        authorization.set_sensitive(true);
        Ok(Self { authorization, until: lifetime.and_then(|left| Instant::now().checked_add(left / 10 * 9)) })
    }

    fn is_held(&self) -> bool { self.until.is_none_or(|until| Instant::now() < until) }
}

#[async_trait]
pub trait Issuer: Debug + Send + Sync {
    async fn issue(&self) -> Result<Grant, ProviderError>;
}

#[derive(Debug)]
struct Renewed {
    issuer: Arc<dyn Issuer>,
    held: Mutex<Option<Grant>>,
}

impl Renewed {
    async fn authorization(&self, refused: Option<&HeaderValue>) -> Result<HeaderValue, ProviderError> {
        let mut held = self.held.lock().await;
        let grant = match held.take_if(|grant| !grant.is_held() || Some(&grant.authorization) == refused) {
            None if let Some(grant) = &*held => grant.clone(),
            _ => self.issuer.issue().await.map_err(|error| ProviderError::Unissued(Box::new(error)))?,
        };
        Ok(held.insert(grant).authorization.clone())
    }
}

#[derive(Debug, Clone)]
enum Authorization {
    Stated(Option<HeaderValue>),
    Renewed(Arc<Renewed>),
}

#[derive(Debug, Clone)]
pub struct Client {
    provider: Provider,
    http: reqwest::Client,
    endpoint: Url,
    authorization: Authorization,
}

impl Client {
    pub fn new(provider: Provider, http: reqwest::Client, endpoint: Url) -> Result<Self, ProviderError> {
        (!endpoint.cannot_be_a_base() && endpoint.has_host()).ok_or_else(|| provider.refuse(&endpoint, "the API needs a hierarchical URL"))?;
        Ok(Self { provider, http, endpoint, authorization: Authorization::Stated(None) })
    }

    pub fn hosted(provider: Provider, endpoint: &str) -> Result<Self, ProviderError> { Self::new(provider, client()?, Url::parse(endpoint).map_err(ProviderError::sdk(provider, "address the API"))?) }

    pub fn authorized(self, scheme: &str, token: &str) -> Result<Self, ProviderError> {
        let grant = Grant::new(self.provider, scheme, token, None)?;
        Ok(Self { authorization: Authorization::Stated(Some(grant.authorization)), ..self })
    }

    #[must_use]
    pub fn issued(self, issuer: Arc<dyn Issuer>) -> Self { Self { authorization: Authorization::Renewed(Arc::new(Renewed { issuer, held: Mutex::default() })), ..self } }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> {
        let unusable = || self.provider.refuse(&self.endpoint, "a path segment names no resource of the API");
        let mut url = self.endpoint.clone();
        let segments = path.into_iter().map(|segment| (!matches!(segment, "" | "." | "..")).then_some(segment).ok_or_else(unusable)).collect::<Result<Vec<_>, _>>()?;
        url.path_segments_mut().map_err(|()| unusable())?.pop_if_empty().extend(segments);
        Ok(self.at(method, url))
    }

    pub(crate) fn at(&self, method: Method, url: Url) -> RequestBuilder { self.http.request(method, url) }

    pub async fn send(&self, request: RequestBuilder) -> Result<Response, ProviderError> { self.sent(request, false).boxed().await }

    pub async fn query(&self, request: RequestBuilder) -> Result<Response, ProviderError> { self.sent(request, true).boxed().await }

    async fn sent(&self, unsent: RequestBuilder, is_query: bool) -> Result<Response, ProviderError> {
        let (client, request) = built(self.provider, unsent)?;
        let bearing = async |held: &HeaderValue| {
            let mut copy = request.try_clone().ok_or_else(|| self.provider.refuse(&self.endpoint, STREAMED))?;
            copy.headers_mut().insert(AUTHORIZATION, held.clone());
            send(self.provider, client.clone(), copy, is_query).await
        };
        match &self.authorization {
            Authorization::Stated(None) => send(self.provider, client, request, is_query).await,
            Authorization::Stated(Some(held)) => bearing(held).await,
            Authorization::Renewed(renewed) => {
                let held = renewed.authorization(None).await?;
                match bearing(&held).await? {
                    refused if refused.status == StatusCode::UNAUTHORIZED => match renewed.authorization(Some(&held)).await? {
                        same if same == held => Ok(refused),
                        issued => bearing(&issued).await,
                    },
                    answer => Ok(answer),
                }
            }
        }
    }

    pub async fn get<'path, T>(&self, path: impl IntoIterator<Item = &'path str>, query: &[(&str, &str)]) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.send(self.request(Method::GET, path)?.query(query)).await?.decode()
    }

    pub async fn find<'path, T>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        present(self.get(path, &[]).await)
    }

    pub async fn ask<'path, T>(&self, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.query(self.request(Method::POST, path)?.json(body)).await?.decode()
    }

    pub async fn write<'path, T>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.send(self.request(method, path)?.json(body)).await.and_then(Response::decode).map_err(ProviderError::mutation)
    }

    pub async fn submit<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: Option<&impl Serialize>) -> Result<(), ProviderError> {
        self.send(stating(self.request(method, path)?, body)).await.and_then(Response::accepted).map(drop).map_err(ProviderError::mutation)
    }

    pub async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), ProviderError> { present(self.submit(Method::DELETE, path, None::<&Value>).await).map(drop) }

    pub fn follow<T>(&self, mut first: Url, next: fn(&mut T) -> Option<String>) -> impl Stream<Item = Result<T, ProviderError>> + '_
    where T: DeserializeOwned + Send + 'static {
        first.set_fragment(None);
        let origin = first.origin() == self.endpoint.origin() && first.username().is_empty() && first.password().is_none();
        let first = origin.then_some(first).ok_or_else(|| self.provider.refuse(&self.endpoint, "the first page is outside the API endpoint"));
        linked(self.provider, first, str::eq, next, |url| async { self.send(self.at(Method::GET, url)).await?.decode() }.boxed())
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
    pub fn accepted(self) -> Result<Self, ProviderError> { if self.status.is_success() { Ok(self) } else { Err(self.refused()) } }

    pub fn decode<T>(self) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        let Self { call, body, .. } = self.accepted()?;
        parse(&body).map_err(|source| ProviderError::Undecoded { call, source })
    }

    pub(crate) fn refused(self) -> ProviderError {
        let body = String::from_utf8_lossy(self.body.get(..REFUSAL_BYTES).unwrap_or(&self.body)).into_owned();
        ProviderError::Answered { after: self.retry_after(), call: self.call, status: self.status, body }
    }

    fn redirection(&self) -> Result<Option<Url>, ProviderError> {
        let link = match self.status {
            StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT => self.headers.get(LOCATION).and_then(|link| link.to_str().ok()),
            _ => None,
        };
        continuation(self.call.provider, &self.call.endpoint, link.unwrap_or_default(), |_, _| true)
    }

    pub(crate) fn retry_after(&self) -> Option<Duration> { retry_after(|name| self.headers.get(name)?.to_str().ok()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn builder() -> ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_mins(1))
}

pub(crate) fn stating(request: RequestBuilder, body: Option<&impl Serialize>) -> RequestBuilder {
    match body {
        Some(body) => request.json(body),
        None => request,
    }
}

pub fn client() -> Result<reqwest::Client, ProviderError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_try_init(|| builder().https_only(true).build().map_err(ProviderError::Client)).cloned()
}

pub async fn read<T>(provider: Provider, request: RequestBuilder) -> Result<T, ProviderError>
where T: DeserializeOwned {
    let (client, unsent) = built(provider, request)?;
    send(provider, client, unsent, false).await?.decode()
}

pub fn parse<'body, T>(body: &'body [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'body> {
    let mut json = serde_json::Deserializer::from_slice(body);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

#[must_use]
pub fn stated(body: Value) -> Value {
    match body {
        Value::Object(fields) => fields.into_iter().filter(|(_, value)| !value.is_null()).map(|(field, value)| (field, stated(value))).collect(),
        Value::Array(items) => items.into_iter().map(stated).collect(),
        value => value,
    }
}

fn built(provider: Provider, unsent: RequestBuilder) -> Result<(reqwest::Client, Request), ProviderError> {
    let (client, request) = unsent.build_split();
    request.map_err(ProviderError::sdk(provider, "build the request")).map(|request| (client, request))
}

fn send(provider: Provider, client: reqwest::Client, request: Request, is_query: bool) -> BoxFuture<'static, Result<Response, ProviderError>> { exchanged(provider, client, request, is_query).boxed() }

async fn exchanged(provider: Provider, client: reqwest::Client, request: Request, is_query: bool) -> Result<Response, ProviderError> {
    let is_followed = matches!(*request.method(), Method::GET | Method::HEAD) && request.body().is_none();
    let is_read = is_query || is_followed;
    let hop = async |address: Url| {
        let mut copy = request.try_clone().ok_or_else(|| provider.refuse(&address, STREAMED))?;
        copy.url_mut().clone_from(&address);
        let call = Call { provider, endpoint: Box::new(address) };
        let response = exchange(&client, copy, &call).await.map_err(|source| ProviderError::Exchange { call, source })?;
        let next = if is_followed { response.redirection() } else { Ok(None) };
        Ok((response, next))
    };
    let attempt = async || {
        let answered = pages(provider, request.url().clone(), hop).try_fold(None, async |_, response| Ok(Some(response))).await.map_err(Err)?;
        match answered.ok_or_else(|| Err(ProviderError::incomplete(provider, request.url())))? {
            response if repeats(response.status, is_read) => Err(Ok(response)),
            response => Ok(response),
        }
    };
    let is_due = |left: &Result<Response, ProviderError>| match left {
        Ok(_) => true,
        Err(ProviderError::Exchange { source, .. }) => !source.is_builder() && (is_read || Answer::of(source).is_unsent),
        Err(_) => false,
    };
    let wait = |left: &Result<Response, ProviderError>, planned: Option<Duration>| match left.as_ref().ok().and_then(Response::retry_after) {
        Some(asked) => planned.and(Some(asked)).filter(|asked| *asked <= Duration::from_mins(1)),
        None => planned,
    };
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_due).adjust(wait).await.or_else(identity)
}

fn repeats(status: StatusCode, is_read: bool) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || is_read && status != StatusCode::NOT_IMPLEMENTED && (status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT)
}

async fn exchange(client: &reqwest::Client, request: Request, call: &Call) -> Result<Response, reqwest::Error> {
    let mut response = client.execute(request).await?;
    let (status, headers) = (response.status(), core::mem::take(response.headers_mut()));
    let body = match response.bytes().await {
        Err(_) if status.is_client_error() => Bytes::new(),
        body => body?,
    };
    Ok(Response { call: call.clone(), status, headers, body })
}

pub(crate) fn retry_after<'header>(text: impl Fn(&'static str) -> Option<&'header str>) -> Option<Duration> {
    let milliseconds = || ["x-amz-retry-after", "x-ms-retry-after-ms", "retry-after-ms"].into_iter().find_map(|name| text(name)?.parse().ok()).map(Duration::from_millis);
    let seconds = || {
        [
            "retry-after",
            "x-ms-ratelimit-microsoft.costmanagement-qpu-retry-after",
            "x-ms-ratelimit-microsoft.costmanagement-tenant-retry-after",
            "x-ms-ratelimit-microsoft.costmanagement-client-retry-after",
        ]
        .into_iter()
        .filter_map(|name| text(name)?.parse().ok())
        .max()
        .map(Duration::from_secs)
    };
    let date = || DateTimeParser::new().parse_timestamp(text("retry-after")?).ok()?.duration_since(Timestamp::now()).try_into().ok();
    milliseconds().or_else(seconds).or_else(date).filter(|asked| !asked.is_zero())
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

pub(crate) fn linked<'read, Page: 'read>(
    provider: Provider,
    first: Result<Url, ProviderError>,
    is_same_path: fn(&str, &str) -> bool,
    next: fn(&mut Page) -> Option<String>,
    read: impl Fn(Url) -> BoxFuture<'read, Result<Page, ProviderError>> + 'read,
) -> impl Stream<Item = Result<Page, ProviderError>> + 'read {
    let followed = move |address: Url| {
        read(address.clone()).map_ok(move |mut page| {
            let next = next(&mut page).map(|link| continuation(provider, &address, &link, is_same_path)).transpose().map(Option::flatten);
            (page, next)
        })
    };
    match first {
        Ok(first) => pages(provider, first, followed).left_stream(),
        Err(error) => stream::once(ready(Err(error))).right_stream(),
    }
}

pub async fn gather<T>(rows: impl Stream<Item = Result<T, ProviderError>>) -> (Vec<T>, Option<ProviderError>) {
    let mut held = Vec::new();
    let read = rows.map_ok(|row| held.push(row)).try_collect::<()>().await;
    (held, read.err())
}

pub fn continuation(provider: Provider, current: &Url, link: &str, same_path: impl FnOnce(&str, &str) -> bool) -> Result<Option<Url>, ProviderError> {
    let refused = ProviderError::sdk(provider, "follow a link");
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
