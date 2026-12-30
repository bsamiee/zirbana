use core::any::{Any, TypeId};
use core::{cell::RefCell, convert::identity, fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, OnceLock, nonpoison};

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, Stream, TryStreamExt, stream};
use jiff::{Timestamp, fmt::rfc2822::DateTimeParser};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, LOCATION};
use reqwest::{ClientBuilder, Method, Request, RequestBuilder, StatusCode, Url, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use serde_path_to_error::Track;
use tokio::sync::{Mutex, OnceCell};
use tokio::{task_local, time::Instant};
use uuid::Uuid;

use crate::errors::{Answer, Call, ProviderError, causes, is_unconnected, present};
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const REPEATS: usize = 3;

task_local! {
    static HOST_REACHABILITY: RefCell<BTreeMap<String, Result<(), (Provider, Arc<ProviderError>)>>>;
}

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Cache(Arc<nonpoison::Mutex<BTreeMap<(TypeId, String), Arc<dyn Any + Send + Sync>>>>);

impl Cache {
    pub async fn get<T, E>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where T: Clone + Send + Sync + 'static {
        let slot = Arc::clone(self.0.lock().entry((TypeId::of::<T>(), key.to_owned())).or_insert_with(|| Arc::<OnceCell<T>>::default()));
        slot.downcast::<OnceCell<T>>().unwrap_or_default().get_or_try_init(|| load()).await.cloned()
    }
}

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
}

#[async_trait]
pub trait Issuer: fmt::Debug + Send + Sync {
    async fn issue(&self) -> Result<Grant, ProviderError>;
}

#[derive(Debug)]
enum Login {
    Fixed(Option<Grant>),
    Issued { credential_key: String, issuer: Arc<dyn Issuer>, cached_grant: Mutex<Option<Grant>> },
}

impl Login {
    async fn authorization(&self, provider: Provider, refused: Option<&HeaderValue>) -> Result<Option<HeaderValue>, ProviderError> {
        let (credential_key, issuer, cached_grant) = match self {
            Self::Fixed(grant) => return Ok(grant.as_ref().map(|grant| grant.authorization.clone())),
            Self::Issued { credential_key, issuer, cached_grant } => (credential_key, issuer, cached_grant),
        };
        let mut cached_grant = cached_grant.lock().await;
        let needs_refresh = |grant: &Grant| grant.until.is_some_and(|until| until <= Instant::now()) || refused == Some(&grant.authorization);
        if cached_grant.as_ref().is_none_or(needs_refresh) {
            *cached_grant = None;
            reachability(credential_key).transpose()?;
            let unissued = |error: ProviderError| match error {
                ProviderError::SignedOut { .. } => record_unreachable(provider, credential_key, error),
                _ if causes(&error).any(is_unconnected) => record_unreachable(provider, credential_key, ProviderError::Unissued(Box::new(error))),
                _ => ProviderError::Unissued(Box::new(error)),
            };
            *cached_grant = Some(issuer.issue().await.map_err(unissued)?);
            record_reachable(credential_key);
        }
        Ok(cached_grant.as_ref().map(|grant| grant.authorization.clone()))
    }
}

#[derive(derive_more::Debug, Clone)]
pub struct Client {
    provider: Provider,
    http: reqwest::Client,
    pub(crate) host: String,
    pub(crate) endpoint: Url,
    login: Arc<Login>,
    headers: HeaderMap,
    leaves_unnamed_limits: bool,
    #[debug(skip)]
    fence: Option<Arc<dyn Fn() -> BoxFuture<'static, io::Result<()>> + Send + Sync>>,
    pub cache: Cache,
}

impl Client {
    pub fn new(provider: Provider, http: reqwest::Client, endpoint: Url) -> Result<Self, ProviderError> {
        (!endpoint.cannot_be_a_base() && endpoint.has_host()).ok_or_else(|| provider.refuse(&endpoint, "the API needs a hierarchical URL"))?;
        Ok(Self {
            provider,
            http,
            host: endpoint.authority().to_owned(),
            endpoint,
            login: Arc::new(Login::Fixed(None)),
            headers: HeaderMap::new(),
            leaves_unnamed_limits: false,
            fence: None,
            cache: Cache::default(),
        })
    }

    pub fn hosted(provider: Provider, endpoint: &str) -> Result<Self, ProviderError> { Self::new(provider, client()?, Url::parse(endpoint).map_err(ProviderError::sdk(provider, "address the API"))?) }

    pub fn authorized(self, scheme: &str, token: &str) -> Result<Self, ProviderError> {
        Ok(Self { login: Arc::new(Login::Fixed(Some(Grant::new(self.provider, scheme, token, None)?))), cache: Cache::default(), ..self })
    }

    #[must_use]
    pub fn fenced<F>(self, fence: impl Fn() -> F + Send + Sync + 'static) -> Self
    where F: Future<Output = io::Result<()>> + Send + 'static {
        Self { fence: Some(Arc::new(move || fence().boxed())), ..self }
    }

    #[must_use]
    pub fn with_headers(self, headers: HeaderMap) -> Self { Self { headers, ..self } }

    #[must_use]
    pub fn leaving_unnamed_limits(self) -> Self { Self { leaves_unnamed_limits: true, ..self } }

    #[must_use]
    pub fn issued(self, issuer: Arc<dyn Issuer>) -> Self {
        let cached_grant = match &*self.login {
            Login::Fixed(grant) => Mutex::new(grant.clone()),
            Login::Issued { .. } => Mutex::default(),
        };
        Self { login: Arc::new(Login::Issued { credential_key: Uuid::new_v4().to_string(), issuer, cached_grant }), cache: Cache::default(), ..self }
    }

    pub fn url<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Url, ProviderError> {
        let unusable = || self.provider.refuse(&self.endpoint, "a path segment names no resource of the API");
        let mut url = self.endpoint.clone();
        let segments = path.into_iter().map(|segment| (!matches!(segment, "" | "." | "..")).then_some(segment).ok_or_else(unusable)).collect::<Result<Vec<_>, _>>()?;
        url.path_segments_mut().map_err(|()| unusable())?.pop_if_empty().extend(segments);
        Ok(url)
    }

    pub fn at<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Self, ProviderError> { Ok(Self { endpoint: self.url(path)?, ..self.clone() }) }

    pub fn within(&self, link: &str) -> Result<Url, ProviderError> {
        let url = self.endpoint.join(link).map_err(ProviderError::sdk(self.provider, "follow a link"))?;
        let is_own = url.origin() == self.endpoint.origin() && url.username().is_empty() && url.password().is_none();
        is_own.then_some(url).ok_or_else(|| self.provider.refuse(link, "it leads away from the API"))
    }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> { Ok(self.http.request(method, self.url(path)?)) }

    pub fn to(&self, method: Method, link: &str) -> Result<RequestBuilder, ProviderError> { Ok(self.http.request(method, self.within(link)?)) }

    pub async fn send(&self, request: RequestBuilder) -> Result<Response, ProviderError> { self.sent(request, false).await }

    pub async fn query(&self, request: RequestBuilder) -> Result<Response, ProviderError> { self.sent(request, true).await }

    fn sent(&self, unsent: RequestBuilder, is_query: bool) -> BoxFuture<'_, Result<Response, ProviderError>> {
        let answered = async move {
            let (client, request) = unsent.build_split();
            let request = request.map_err(ProviderError::sdk(self.provider, "build the request"))?;
            let held = self.login.authorization(self.provider, None).await?;
            let answer = self.exchanged(&client, &request, held.as_ref(), is_query).await?;
            if answer.status != StatusCode::UNAUTHORIZED {
                return Ok(answer);
            }
            let issued = self.login.authorization(self.provider, held.as_ref()).await?;
            if issued == held { Ok(answer) } else { self.exchanged(&client, &request, issued.as_ref(), is_query).await }
        };
        answered.boxed()
    }

    async fn exchanged(&self, client: &reqwest::Client, request: &Request, authorization: Option<&HeaderValue>, is_query: bool) -> Result<Response, ProviderError> {
        let is_safe = matches!(*request.method(), Method::GET | Method::HEAD) && request.body().is_none();
        let is_read = is_query || is_safe;
        let fence = self.fence.as_deref().filter(|_| !is_read);
        reachability(&self.host).transpose()?;
        let hop = async |address: &Url| {
            let mut copy = request.try_clone().ok_or_else(|| self.provider.refuse(address, "a streamed body cannot be sent again"))?;
            copy.url_mut().clone_from(address);
            copy.headers_mut().extend(self.headers.clone());
            copy.headers_mut().extend(authorization.map(|held| (AUTHORIZATION, held.clone())));
            let call = || Call { provider: self.provider, endpoint: Box::new(address.clone()) };
            let exchange_error = |source| ProviderError::Exchange { call: call(), source };
            if let Some(admit) = fence {
                admit().await.map_err(ProviderError::NotSent)?;
                let single_use = reqwest::Body::wrap(copy.body_mut().take().unwrap_or_default());
                *copy.body_mut() = Some(single_use);
            }
            let mut response = client.execute(copy).await.map_err(exchange_error)?;
            let (status, headers) = (response.status(), core::mem::take(response.headers_mut()));
            let body = response.bytes().await.or_else(|broken| status.is_client_error().then(Bytes::new).ok_or(broken)).map_err(exchange_error)?;
            Ok(Response { call: call(), status, headers, body })
        };
        let attempt = async || {
            let answer = hop(request.url()).await.map_err(Err)?;
            let moved = answer.headers.get(LOCATION).filter(|_| is_safe && answer.status.is_redirection()).and_then(|link| self.within(request.url().join(link.to_str().ok()?).ok()?.as_str()).ok());
            match OptionFuture::from(moved.as_ref().map(hop)).await.transpose().map_err(Err)?.unwrap_or(answer) {
                answer if answer.status == StatusCode::TOO_MANY_REQUESTS || is_read && matches!(answer.status.as_u16(), 408 | 500 | 502..=599) => Err(Ok(answer)),
                answer => Ok(answer),
            }
        };
        let is_repeatable = |failure: &reqwest::Error| is_read || Answer::of(failure).is_unsent;
        let is_due = |left: &Result<Response, ProviderError>| match left {
            Ok(answer) => !self.leaves_unnamed_limits || answer.status != StatusCode::TOO_MANY_REQUESTS || answer.retry_after().is_some(),
            Err(ProviderError::Exchange { source, .. }) => !source.is_builder() && is_repeatable(source) && !matches!(reachability(&self.host), Some(Err(_))),
            Err(_) => false,
        };
        let wait = |left: &Result<Response, ProviderError>, planned: Option<Duration>| match left.as_ref().ok().and_then(Response::retry_after) {
            Some(asked) => planned.and(Some(asked)).filter(|asked| *asked <= Duration::from_mins(1)),
            None => planned,
        };
        match attempt.retry(ExponentialBuilder::default().with_max_times(REPEATS).with_jitter()).when(is_due).adjust(wait).await.or_else(identity) {
            Err(ProviderError::Exchange { call, source }) if source.is_request() && is_repeatable(&source) =>
                Err(record_unreachable(self.provider, &self.host, ProviderError::Exchange { call, source })),
            answer => answer.inspect(|_| record_reachable(&self.host)),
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
        self.send(body.into_iter().fold(self.request(method, path)?, RequestBuilder::json)).await.and_then(Response::accepted).map(drop).map_err(ProviderError::mutation)
    }

    pub async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<(), ProviderError> { present(self.submit(Method::DELETE, path, None::<&Value>).await).map(drop) }

    pub fn follow<Page, Row>(&self, first: Url, read: fn(Page) -> (Vec<Row>, Option<String>)) -> impl Stream<Item = Result<Row, ProviderError>> + '_
    where
        Page: DeserializeOwned + 'static,
        Row: Send + 'static,
    {
        pages(self.provider, String::from(first), move |link: String| {
            async move {
                let (rows, next) = read(self.send(self.to(Method::GET, &link)?).await?.decode()?);
                Ok((rows, next.filter(|stated| !stated.is_empty()).map(|href| self.within(&href).map(String::from)).transpose()))
            }
            .boxed()
        })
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

    #[cfg(any(feature = "doppler", feature = "openbao"))]
    pub(crate) fn secret_payload<T: DeserializeOwned>(&self, resource: impl fmt::Display) -> Result<T, ProviderError> {
        parse(&self.body).map_err(|_| ProviderError::Unusable { provider: self.call.provider, defect: "malformed secret data", resource: resource.to_string() })
    }

    pub(crate) fn refused(self) -> ProviderError {
        let body = String::from_utf8_lossy(self.body.get(..4096).unwrap_or(&self.body)).into_owned();
        ProviderError::Answered { after: self.retry_after(), call: self.call, status: self.status, codes: Vec::new(), body }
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

pub fn client() -> Result<reqwest::Client, ProviderError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_try_init(|| builder().https_only(true).build().map_err(ProviderError::Client)).cloned()
}

pub fn parse<'body, T>(body: &'body [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'body> {
    let mut json = serde_json::Deserializer::from_slice(body);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

#[must_use]
pub fn omit_nulls(body: Value) -> Value {
    match body {
        Value::Object(fields) => fields.into_iter().filter(|(_, value)| !value.is_null()).map(|(field, value)| (field, omit_nulls(value))).collect(),
        Value::Array(items) => items.into_iter().map(omit_nulls).collect(),
        value => value,
    }
}

pub(crate) fn retry_after<'header>(text: impl Fn(&'static str) -> Option<&'header str>) -> Option<Duration> {
    const SECONDS: [&str; 4] = [
        "retry-after",
        "x-ms-ratelimit-microsoft.costmanagement-qpu-retry-after",
        "x-ms-ratelimit-microsoft.costmanagement-tenant-retry-after",
        "x-ms-ratelimit-microsoft.costmanagement-client-retry-after",
    ];
    let longest = |names: &[&'static str]| names.iter().filter_map(|name| text(name)?.parse::<u64>().ok()).max();
    let milliseconds = || longest(&["x-amz-retry-after", "x-ms-retry-after-ms", "retry-after-ms"]).map(Duration::from_millis);
    let seconds = || longest(&SECONDS).map(Duration::from_secs);
    let date = || DateTimeParser::new().parse_timestamp(text("retry-after")?).ok()?.duration_since(Timestamp::now()).try_into().ok();
    milliseconds().or_else(seconds).or_else(date).filter(|asked| !asked.is_zero())
}

// --- [PAGES]

pub fn pages<'read, Cursor, Page, Fetch>(provider: Provider, first: Cursor, request: impl FnMut(Cursor) -> Fetch + 'read) -> impl Stream<Item = Result<Page::Item, ProviderError>> + 'read
where
    Cursor: Clone + Ord + 'read,
    Page: IntoIterator + 'read,
    Fetch: Future<Output = Result<(Page, Result<Option<Cursor>, ProviderError>), ProviderError>> + 'read,
{
    let read = stream::try_unfold((Ok(Some(first)), BTreeSet::new(), (provider, request)), async |(cursor, mut seen, (target, mut read))| match cursor? {
        None => Ok(None),
        Some(cursor) => {
            seen.insert(cursor.clone()).then_some(()).ok_or_else(|| ProviderError::sdk(target, "read the next page")("the provider repeated a page"))?;
            let (page, next) = read(cursor).await?;
            Ok(Some((page, (next, seen, (target, read)))))
        }
    });
    read.map_ok(|page| stream::iter(page.into_iter().map(Ok))).try_flatten()
}

pub async fn gather<T>(rows: impl Stream<Item = Result<T, ProviderError>>) -> (Vec<T>, Option<ProviderError>) {
    let mut held = Vec::new();
    let read = rows.map_ok(|row| held.push(row)).try_collect::<()>().await;
    (held, read.err())
}

// --- [REACHABILITY]

pub async fn fail_fast<T>(work: impl Future<Output = T>) -> T { HOST_REACHABILITY.scope(RefCell::default(), work).await }

#[must_use]
pub fn reachability(host: &str) -> Option<Result<(), ProviderError>> {
    let found = HOST_REACHABILITY.try_with(|hosts| hosts.borrow().get(host).cloned()).unwrap_or(Some(Ok(())))?;
    Some(found.map_err(|(provider, source)| unreachable(provider, source)))
}

pub fn record_reachable(host: &str) { record_reachability(host, Ok(())); }

#[must_use]
pub fn record_unreachable(provider: Provider, host: &str, failure: ProviderError) -> ProviderError {
    match reachability(host) {
        Some(Err(earlier)) => earlier,
        Some(Ok(())) => failure,
        None => {
            let source = Arc::new(failure);
            record_reachability(host, Err((provider, Arc::clone(&source))));
            unreachable(provider, source)
        }
    }
}

fn unreachable(provider: Provider, source: Arc<ProviderError>) -> ProviderError { ProviderError::shared(&*source).unwrap_or(ProviderError::Unreachable { provider, source }) }

fn record_reachability(host: &str, found: Result<(), (Provider, Arc<ProviderError>)>) {
    HOST_REACHABILITY.try_with(|hosts| drop(hosts.borrow_mut().insert(host.to_owned(), found))).unwrap_or_default();
}
