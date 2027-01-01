use core::any::{Any, TypeId};
use core::{cell::RefCell, fmt, future::ready, mem, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, OnceLock, nonpoison};

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use jiff::{Timestamp, fmt::rfc2822::DateTimeParser};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, LOCATION};
use reqwest::{ClientBuilder, Method, Request, RequestBuilder, StatusCode, Url, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use serde_path_to_error::Track;
use tokio::sync::Mutex;
use tokio::{task_local, time::Instant};
use uuid::Uuid;

use crate::errors::{Answer, Call, ProviderError, Status, causes, is_unconnected, present};
use crate::operations::{Operation, Progress, gone};
use crate::polling::{Limits, uncontended};
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const REPEATS: usize = 3;

task_local! {
    static REACHABILITY: RefCell<BTreeMap<String, Option<ProviderError>>>;
}

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Cache(Arc<nonpoison::Mutex<BTreeMap<(TypeId, String), Arc<dyn Any + Send + Sync>>>>);

impl Cache {
    pub async fn get<T, E>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where T: Clone + Send + Sync + 'static {
        self.renewed(key, |_| true, load).await
    }

    pub async fn renewed<T, E>(&self, key: &str, lasts: impl Fn(&T) -> bool, load: impl AsyncFnOnce() -> Result<T, E>) -> Result<T, E>
    where T: Clone + Send + Sync + 'static {
        let slot = Arc::clone(self.0.lock().entry((TypeId::of::<T>(), key.to_owned())).or_insert_with(|| Arc::<Mutex<Option<T>>>::default()));
        let slot = slot.downcast::<Mutex<Option<T>>>().unwrap_or_default();
        let mut held = slot.lock().await;
        match held.as_ref().filter(|value| lasts(value)).cloned() {
            Some(value) => Ok(value),
            None => load().await.map(|value| held.insert(value).clone()),
        }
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

#[derive(derive_more::Debug)]
struct Login {
    key: String,
    #[debug(skip)]
    issue: Box<dyn Fn() -> BoxFuture<'static, Result<Grant, ProviderError>> + Send + Sync>,
    grant: Mutex<Option<Grant>>,
}

impl Login {
    async fn authorization(&self, provider: Provider, refused: Option<&HeaderValue>) -> Result<HeaderValue, ProviderError> {
        let mut held = self.grant.lock().await;
        let lasts = |grant: &Grant| grant.until.is_none_or(|until| until > Instant::now()) && refused != Some(&grant.authorization);
        let unissued = |error: ProviderError| {
            let is_refused = matches!(error.status(), Status::Unauthenticated | Status::Forbidden | Status::Invalid);
            Answer::from(if is_refused { Status::Unauthenticated } else { Status::Unsent }).error(provider, "issue a credential", error)
        };
        let grant = match held.take().filter(lasts) {
            Some(grant) => grant,
            None => reach(provider, &self.key, (self.issue)().map_err(unissued)).await?,
        };
        Ok(held.insert(grant).authorization.clone())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Protocol {
    pub open: fn(Response) -> Result<Response, ProviderError> = Response::accepted,
    pub page_size: Option<(&'static str, &'static str)> = None,
    pub limits: Limits = Limits { .. },
    pub sends_nulls: bool = false,
}

#[derive(derive_more::Debug, Clone)]
pub struct Client {
    provider: Provider,
    protocol: Protocol,
    http: reqwest::Client,
    pub(crate) host: String,
    pub(crate) endpoint: Url,
    login: Option<Arc<Login>>,
    headers: HeaderMap,
    #[debug(skip)]
    fence: Option<Arc<dyn Fn() -> BoxFuture<'static, io::Result<()>> + Send + Sync>>,
    pub cache: Cache,
}

impl Client {
    pub fn new(provider: Provider, http: reqwest::Client, endpoint: Url) -> Result<Self, ProviderError> {
        (!endpoint.cannot_be_a_base() && endpoint.has_host()).ok_or_else(|| provider.refuse(&endpoint, "the API needs a hierarchical URL"))?;
        Ok(Self { provider, protocol: Protocol { .. }, http, host: endpoint.authority().to_owned(), endpoint, login: None, headers: HeaderMap::new(), fence: None, cache: Cache::default() })
    }

    pub fn hosted(provider: Provider, endpoint: &str) -> Result<Self, ProviderError> { Self::new(provider, client()?, Url::parse(endpoint).map_err(ProviderError::sdk(provider, "address the API"))?) }

    pub fn authorized(self, scheme: &str, token: &str) -> Result<Self, ProviderError> {
        let Grant { authorization, .. } = Grant::new(self.provider, scheme, token, None)?;
        Ok(Self { cache: Cache::default(), ..self }.with_headers(HeaderMap::from_iter([(AUTHORIZATION, authorization)])))
    }

    pub fn issued<F>(self, issue: impl Fn() -> F + Send + Sync + 'static, first: Option<Grant>) -> Self
    where F: Future<Output = Result<Grant, ProviderError>> + Send + 'static {
        let login = Login { key: Uuid::new_v4().to_string(), issue: Box::new(move || issue().boxed()), grant: Mutex::new(first) };
        Self { login: Some(Arc::new(login)), cache: Cache::default(), ..self }
    }

    pub fn fenced<F>(self, fence: impl Fn() -> F + Send + Sync + 'static) -> Self
    where F: Future<Output = io::Result<()>> + Send + 'static {
        Self { fence: Some(Arc::new(move || fence().boxed())), ..self }
    }

    pub fn with_headers(mut self, headers: HeaderMap) -> Self {
        self.headers.extend(headers);
        self
    }

    pub fn with_protocol(self, protocol: Protocol) -> Self { Self { protocol, ..self } }

    pub const fn limits(&self) -> Limits { self.protocol.limits }

    pub fn url<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Url, ProviderError> {
        let unusable = || self.provider.refuse(&self.endpoint, "a path segment names no resource of the API");
        let mut url = self.endpoint.clone();
        let segments = path.into_iter().map(|segment| (!matches!(segment, "" | "." | "..")).then_some(segment).ok_or_else(unusable)).collect::<Result<Vec<_>, _>>()?;
        url.path_segments_mut().map_err(|()| unusable())?.pop_if_empty().extend(segments);
        Ok(url)
    }

    pub fn at<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Self, ProviderError> { Ok(Self { endpoint: self.url(path)?, ..self.clone() }) }

    pub fn request<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>) -> Result<RequestBuilder, ProviderError> { Ok(self.http.request(method, self.url(path)?)) }
    pub fn to(&self, method: Method, link: &str) -> Result<RequestBuilder, ProviderError> { Ok(self.http.request(method, self.linked(link)?)) }

    pub async fn send(&self, request: RequestBuilder) -> Result<Response, ProviderError> { self.sent(request, Method::is_safe).await }
    pub async fn query(&self, request: RequestBuilder) -> Result<Response, ProviderError> { self.sent(request, |_| true).await }

    pub async fn change(&self, request: RequestBuilder, body: Option<&impl Serialize>) -> Result<Response, ProviderError> {
        let stated = body.map(serde_json::to_value).transpose().map_err(ProviderError::sdk(self.provider, "encode the request"))?;
        let stated = if self.protocol.sends_nulls { stated } else { stated.map(omit_nulls) };
        self.send(stated.iter().fold(request, RequestBuilder::json)).await
    }

    fn within(&self, address: Url) -> Result<Url, ProviderError> {
        let is_own = address.origin() == self.endpoint.origin() && address.username().is_empty() && address.password().is_none();
        if is_own { Ok(address) } else { Err(self.provider.refuse(address, "it leads away from the API")) }
    }

    fn linked(&self, link: &str) -> Result<Url, ProviderError> { self.endpoint.join(link).map_err(ProviderError::sdk(self.provider, "follow a link")).and_then(|address| self.within(address)) }

    fn sent(&self, unsent: RequestBuilder, reads: fn(&Method) -> bool) -> BoxFuture<'_, Result<Response, ProviderError>> {
        let answered = async move {
            let (client, request) = unsent.build_split();
            let request = request.map_err(ProviderError::sdk(self.provider, "build the request"))?;
            let is_read = reads(request.method());
            let send = async || {
                let Some(login) = &self.login else { return self.exchanged(&client, &request, None, is_read).await };
                let held = login.authorization(self.provider, None).await?;
                let refused = match self.exchanged(&client, &request, Some(&held), is_read).await {
                    Err(refused) if refused.status() == Status::Unauthenticated => refused,
                    answer => return answer,
                };
                let issued = login.authorization(self.provider, Some(&held)).await?;
                if issued == held { Err(refused) } else { self.exchanged(&client, &request, Some(&issued), is_read).await }
            };
            if is_read { send().await } else { uncontended(self.protocol.limits, Status::Locked, send).await.map_err(ProviderError::mutation) }
        };
        answered.boxed()
    }

    async fn exchanged(&self, client: &reqwest::Client, request: &Request, authorization: Option<&HeaderValue>, is_read: bool) -> Result<Response, ProviderError> {
        let fence = self.fence.as_deref().filter(|_| !is_read);
        reachability(&self.host).transpose()?;
        let hop = async |address: &Url| {
            let mut copy = request.try_clone().ok_or_else(|| self.provider.refuse(address, "a streamed body cannot be sent again"))?;
            copy.url_mut().clone_from(address);
            copy.headers_mut().extend(self.headers.clone());
            copy.headers_mut().extend(authorization.map(|held| (AUTHORIZATION, held.clone())));
            let call = || Box::new(Call { provider: self.provider, method: request.method().clone(), endpoint: address.clone() });
            let unread = |source: reqwest::Error| call().failed("read the answer", source);
            if let Some(admit) = fence {
                admit().await.map_err(ProviderError::NotSent)?;
                let single_use = reqwest::Body::wrap(copy.body_mut().take().unwrap_or_default());
                *copy.body_mut() = Some(single_use);
            }
            let mut response = client.execute(copy).await.map_err(unread)?;
            record_reachable(&self.host);
            let (status, headers) = (response.status(), mem::take(response.headers_mut()));
            let body = response.bytes().await.or_else(|broken| status.is_client_error().then(Bytes::new).ok_or(broken)).map_err(unread)?;
            Ok(Response { call: call(), status, headers, body, next: None, total: None, operation: Operation::default() })
        };
        let attempt = async || {
            let answer = hop(request.url()).await?;
            let target = |link: &HeaderValue| self.within(request.url().join(link.to_str().ok()?).ok()?).ok();
            let moved = answer.headers.get(LOCATION).filter(|_| request.method().is_safe() && answer.status.is_redirection()).and_then(target);
            (self.protocol.open)(OptionFuture::from(moved.as_ref().map(hop)).await.transpose()?.unwrap_or(answer))
        };
        let is_repeatable = |error: &ProviderError| matches!(error.status(), Status::Unsent | Status::Throttled) || is_read && matches!(error.status(), Status::TimedOut | Status::Unknown);
        let is_due = |error: &ProviderError| is_repeatable(error) && !matches!(reachability(&self.host), Some(Err(_)));
        let wait = |error: &ProviderError, planned: Option<Duration>| planned.map(|planned| error.retry_after().unwrap_or(planned)).filter(|pause| *pause <= self.protocol.limits.throttling);
        match attempt.retry(ExponentialBuilder::default().with_max_times(REPEATS).with_jitter()).when(is_due).adjust(wait).await {
            Err(error) if error.transport().is_some_and(reqwest::Error::is_request) && is_repeatable(&error) => Err(record_unreachable(self.provider, &self.host, error)),
            answer => answer,
        }
    }

    // --- [READS]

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

    pub async fn progress<State>(&self, receipt: &Value) -> Result<Progress, ProviderError>
    where State: DeserializeOwned + Into<Progress> {
        let path = self.provider.decode::<String>(receipt)?;
        Ok(self.find::<State>(path.split('/')).await?.map_or(Progress::Expired, Into::into))
    }

    // --- [LISTINGS]

    pub async fn list<'path, 'query, Row>(&self, path: impl IntoIterator<Item = &'path str>, query: impl IntoIterator<Item = (&'query str, &'query str)>) -> Result<Vec<Row>, ProviderError>
    where Row: DeserializeOwned + Send + 'static {
        self.rows(path, query).try_collect().await
    }

    pub fn rows<'path, 'query, Row>(&self, path: impl IntoIterator<Item = &'path str>, query: impl IntoIterator<Item = (&'query str, &'query str)>) -> BoxStream<'_, Result<Row, ProviderError>>
    where Row: DeserializeOwned + Send + 'static {
        self.decoded(self.listing(path, query))
    }

    pub fn pages<'path, 'query, Page, Rows>(
        &self,
        path: impl IntoIterator<Item = &'path str>,
        query: impl IntoIterator<Item = (&'query str, &'query str)>,
        rows: fn(Page) -> Rows,
    ) -> BoxStream<'_, Result<Rows::Item, ProviderError>>
    where
        Page: DeserializeOwned + 'static,
        Rows: IntoIterator<Item: Send, IntoIter: Send> + Send + 'static,
    {
        let read = self.answers(self.listing(path, query)).map(move |answer| answer?.decode().map(rows));
        read.map_ok(|rows| stream::iter(rows.into_iter().map(Ok))).try_flatten().boxed()
    }

    pub fn follow<Row>(&self, first: Url) -> BoxStream<'_, Result<Row, ProviderError>>
    where Row: DeserializeOwned + Send + 'static {
        self.decoded(self.within(first))
    }

    fn listing<'path, 'query>(&self, path: impl IntoIterator<Item = &'path str>, query: impl IntoIterator<Item = (&'query str, &'query str)>) -> Result<Url, ProviderError> {
        let mut first = self.url(path)?;
        first.query_pairs_mut().extend_pairs(query).extend_pairs(self.protocol.page_size);
        Ok(first)
    }

    fn decoded<Row>(&self, first: Result<Url, ProviderError>) -> BoxStream<'_, Result<Row, ProviderError>>
    where Row: DeserializeOwned + Send + 'static {
        let provider = self.provider;
        let read = self.answers(first).map(|answer| answer?.decode::<Option<Vec<Value>>>());
        read.map_ok(move |rows| stream::iter(rows.into_iter().flatten().map(move |row| provider.decode(row)))).try_flatten().boxed()
    }

    fn answers(&self, first: Result<Url, ProviderError>) -> BoxStream<'_, Result<Response, ProviderError>> {
        let read = move |address: Url| {
            async move {
                let mut answer = self.send(self.http.get(address)).await?;
                let next = answer.next.take().filter(|link| !link.is_empty()).map(|link| self.linked(&link)).transpose();
                Ok((Some(answer), next))
            }
            .boxed()
        };
        ready(first).map_ok(move |first| pages(self.provider, first, read)).try_flatten_stream().boxed()
    }

    // --- [CHANGES]

    pub async fn write<'path, T>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.start(method, path, body).await.map(|(content, _)| content)
    }

    pub async fn start<'path, T>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<(T, Operation), ProviderError>
    where T: DeserializeOwned {
        let answer = self.change(self.request(method, path)?, Some(body)).await?;
        Ok((answer.decode().map_err(ProviderError::mutation)?, answer.operation))
    }

    pub async fn submit<'path>(&self, method: Method, path: impl IntoIterator<Item = &'path str>, body: Option<&impl Serialize>) -> Result<Operation, ProviderError> {
        self.change(self.request(method, path)?, body).await.map(|answer| answer.operation)
    }

    pub async fn delete<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Operation, ProviderError> { gone(self.submit(Method::DELETE, path, None::<&Value>).await) }
}

#[derive(Debug)]
pub struct Response {
    pub call: Box<Call>,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub next: Option<String>,
    pub total: Option<u64>,
    pub operation: Operation,
}

impl Response {
    pub fn answer(&self) -> Answer { Answer { status: self.status.into(), after: self.retry_after(), .. } }

    pub fn accepted(self) -> Result<Self, ProviderError> { self.accepted_or(Self::answer) }

    pub fn accepted_or(self, refusal: impl FnOnce(&Self) -> Answer) -> Result<Self, ProviderError> {
        if self.status.is_success() {
            return Ok(self);
        }
        let answer = refusal(&self);
        Err(self.refused(answer))
    }

    pub fn decode<'body, T>(&'body self) -> Result<T, ProviderError>
    where T: Deserialize<'body> {
        parse(&self.body).map_err(|source| self.call.failed("decode the answer", source))
    }

    pub(crate) fn retry_after(&self) -> Option<Duration> { retry_after(|name| self.headers.get(name)?.to_str().ok()) }

    pub(crate) fn secret_payload<T: DeserializeOwned>(&self, resource: impl fmt::Display) -> Result<T, ProviderError> {
        parse(&self.body).map_err(|_| ProviderError::Unusable { provider: self.call.provider, defect: "malformed secret data", resource: resource.to_string() })
    }

    pub(crate) fn refused(self, answer: Answer) -> ProviderError {
        let body = String::from_utf8_lossy(self.body.get(..4096).unwrap_or(&self.body)).into_owned();
        ProviderError::Answered { call: self.call, status: self.status, answer, codes: Vec::new(), body }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub fn client() -> Result<reqwest::Client, ProviderError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_try_init(|| builder().https_only(true).build().map_err(|failure| ProviderError::NotSent(io::Error::other(failure)))).cloned()
}

pub fn parse<'body, T>(body: &'body [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'body> {
    let mut json = serde_json::Deserializer::from_slice(body);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

pub fn omit_nulls(body: Value) -> Value {
    match body {
        Value::Object(fields) => fields.into_iter().filter(|(_, value)| !value.is_null()).map(|(field, value)| (field, omit_nulls(value))).collect(),
        Value::Array(items) => items.into_iter().map(omit_nulls).collect(),
        value => value,
    }
}

pub(crate) fn builder() -> ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_mins(1))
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

// --- [PAGINATION]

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

// --- [REACHABILITY]

pub async fn fail_fast<T>(work: impl Future<Output = T>) -> T { REACHABILITY.scope(RefCell::default(), work).await }

pub async fn reach<T>(provider: Provider, host: &str, request: impl Future<Output = Result<T, ProviderError>>) -> Result<T, ProviderError> {
    reachability(host).transpose()?;
    match request.await {
        Err(failure) if ProviderError::shared(&failure).is_some() || causes(&failure).any(is_unconnected) => Err(record_unreachable(provider, host, failure)),
        answer => answer.inspect(|_| record_reachable(host)),
    }
}

pub(crate) fn reachability(host: &str) -> Option<Result<(), ProviderError>> {
    let found = |failure: &Option<ProviderError>| failure.as_ref().and_then(|failure| ProviderError::shared(failure)).map_or(Ok(()), Err);
    REACHABILITY.try_with(|hosts| hosts.borrow().get(host).map(found)).unwrap_or(Some(Ok(())))
}

pub(crate) fn record_reachable(host: &str) { record_reachability(host, None); }

pub(crate) fn record_unreachable(provider: Provider, host: &str, failure: ProviderError) -> ProviderError {
    match reachability(host) {
        Some(Err(earlier)) => earlier,
        Some(Ok(())) => failure,
        None => {
            let lasting = ProviderError::shared(&failure).unwrap_or_else(|| ProviderError::Unreachable { provider, source: Arc::new(failure) });
            record_reachability(host, ProviderError::shared(&lasting));
            lasting
        }
    }
}

fn record_reachability(host: &str, failure: Option<ProviderError>) { REACHABILITY.try_with(|hosts| drop(hosts.borrow_mut().insert(host.to_owned(), failure))).unwrap_or_default(); }
