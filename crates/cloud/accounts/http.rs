use core::future::ready;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::OnceLock;

use backon::{BackoffBuilder, ExponentialBuilder, Sleeper, TokioSleeper};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{ClientBuilder, Method, Request, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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

    pub(crate) fn at(&self, method: Method, url: Url) -> RequestBuilder { self.http.request(method, url).headers(self.authorization.iter().map(|held| (AUTHORIZATION, held.clone())).collect()) }

    pub async fn send(&self, request: RequestBuilder) -> Result<Response, ProviderError> { send(self.provider, request).await }

    pub async fn get<'path, T>(&self, path: impl IntoIterator<Item = &'path str>, query: &[(&str, &str)]) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        read(self.provider, self.request(Method::GET, path)?.query(query)).await
    }

    pub async fn find<'path, T>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        present(self.get(path, &[]).await)
    }

    pub async fn write<'path, T>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        read(self.provider, self.request(method, path)?.json(body)).await.map_err(ProviderError::mutation)
    }

    pub async fn submit<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: Option<&impl Serialize>) -> Result<(), ProviderError> {
        let request = self.request(method, path)?;
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        self.send(request).await.and_then(Response::accepted).map(drop).map_err(ProviderError::mutation)
    }

    pub async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), ProviderError> { present(self.submit(Method::DELETE, path, None::<&Value>).await).map(drop) }

    pub fn follow<T>(&self, mut first: Url, next: fn(&mut T) -> Option<String>) -> impl Stream<Item = Result<T, ProviderError>> + '_
    where T: DeserializeOwned + Send + 'static {
        first.set_fragment(None);
        let origin = first.origin() == self.endpoint.origin() && first.username().is_empty() && first.password().is_none();
        let first = origin.then_some(first).ok_or_else(|| self.provider.refuse(&self.endpoint, "the first page is outside the API endpoint"));
        linked(self.provider, first, str::eq, next, |url| read(self.provider, self.at(Method::GET, url)).boxed())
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

    pub(crate) fn refused(self) -> ProviderError { ProviderError::Answered { after: self.retry_after(), call: self.call, status: self.status, body: String::from_utf8_lossy(&self.body).into_owned() } }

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

pub(crate) fn present<T>(answer: Result<T, ProviderError>) -> Result<Option<T>, ProviderError> {
    match answer {
        Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
        found => found.map(Some),
    }
}

pub fn parse<'body, T>(body: &'body [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'body> {
    let mut json = serde_json::Deserializer::from_slice(body);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

#[cfg(any(feature = "digitalocean", feature = "incus"))]
pub(crate) fn path_of<'name>(provider: Provider, collections: &[&'name str], id: &'name str) -> Result<Vec<&'name str>, ProviderError> {
    let names = id.split('/').collect::<Vec<_>>();
    (names.len() == collections.len()).ok_or_else(|| provider.refuse(id, "its ID names each resource that holds it, then the resource itself"))?;
    Ok(collections.iter().zip(names).flat_map(|(collection, name)| collection.split('/').chain([name])).collect())
}

#[must_use]
pub fn stated(body: Value) -> Value {
    match body {
        Value::Object(fields) => fields.into_iter().filter(|(_, value)| !value.is_null()).map(|(field, value)| (field, stated(value))).collect(),
        Value::Array(items) => items.into_iter().map(stated).collect(),
        value => value,
    }
}

fn send(provider: Provider, unsent: RequestBuilder) -> BoxFuture<'static, Result<Response, ProviderError>> { exchanged(provider, unsent).boxed() }

async fn exchanged(provider: Provider, unsent: RequestBuilder) -> Result<Response, ProviderError> {
    let (client, built) = unsent.build_split();
    let mut request = built.map_err(ProviderError::sdk(provider, "build the request"))?;
    let call = Call { provider, endpoint: Box::new(request.url().clone()) };
    let is_read = matches!(*request.method(), Method::GET | Method::HEAD) && request.body().is_none();
    let mut delays = ExponentialBuilder::default().with_jitter().build();
    loop {
        let repeated = request.try_clone();
        let answer = exchange(&client, request, &call).await;
        let delay = match &answer {
            Ok(response) if repeats(response.status, is_read) => delays.next().and_then(|delay| response.retry_after().map_or(Some(delay), |wait| (wait <= Duration::from_mins(1)).then_some(wait))),
            Err(error) if is_read && (error.is_connect() || error.is_timeout() || error.is_body()) => delays.next(),
            Ok(_) | Err(_) => None,
        };
        match repeated.zip(delay) {
            Some((next, delay)) => {
                TokioSleeper.sleep(delay).await;
                request = next;
            }
            None => return answer.map_err(|source| ProviderError::Exchange { call, source }),
        }
    }
}

fn repeats(status: StatusCode, is_read: bool) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || is_read && status != StatusCode::NOT_IMPLEMENTED && (status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT)
}

async fn exchange(client: &reqwest::Client, request: Request, call: &Call) -> Result<Response, reqwest::Error> {
    let mut response = client.execute(request).await?;
    let (status, headers) = (response.status(), core::mem::take(response.headers_mut()));
    Ok(Response { call: call.clone(), status, headers, body: response.bytes().await? })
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
