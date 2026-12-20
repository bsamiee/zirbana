use core::time::Duration;
use std::collections::{BTreeSet, HashSet};
use std::sync::OnceLock;

use aws_smithy_http_client::tls::Provider::Rustls;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::sdk_config::SharedHttpClient;
use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::{Stream, stream};
use jiff::Timestamp;
use hickory_resolver::TokioResolver;
use hickory_resolver::net::NetError;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Request, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use zirbana_document::wire;

use crate::account::Provider;
use crate::error::{Call, Exchange, VendorsError, sdk};

pub(crate) fn builder() -> reqwest::ClientBuilder {
    Client::builder().redirect(Policy::none()).connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(60)).retry(reqwest::retry::never())
}

pub(crate) fn client() -> Result<Client, VendorsError> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_try_init(|| builder().https_only(true).build().map_err(VendorsError::Client)).cloned()
}

pub(crate) fn aws_client() -> SharedHttpClient {
    static CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    CLIENT.get_or_init(|| aws_smithy_http_client::Builder::new().tls_provider(Rustls(CryptoMode::AwsLc)).build_https()).clone()
}

pub(crate) fn resolver() -> Result<&'static TokioResolver, NetError> {
    static RESOLVER: OnceLock<TokioResolver> = OnceLock::new();
    RESOLVER.get_or_try_init(|| TokioResolver::builder_tokio()?.build())
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

pub(crate) async fn response(call: &Call, client: Client, request: Request) -> Result<(StatusCode, Bytes), VendorsError> {
    let reply = answer(call, &client, request).await?;
    Ok((reply.status, reply.body))
}

async fn answer(call: &Call, client: &Client, request: Request) -> Result<Reply, VendorsError> {
    let failed = |source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Answer, source };
    match *request.method() {
        Method::GET | Method::HEAD if request.body().is_none() => read(client, request).await,
        _ => receive(client, request).await,
    }
    .map_err(failed)
}

async fn receive(client: &Client, request: Request) -> Result<Reply, reqwest::Error> {
    let mut response = client.execute(request).await?;
    let status = response.status();
    let headers = core::mem::take(response.headers_mut());
    let body = response.bytes().await?;
    Ok(Reply { status, headers, body })
}

async fn read(client: &Client, request: Request) -> Result<Reply, reqwest::Error> {
    enum Failure {
        Reply(Reply),
        Exchange(reqwest::Error),
        Streaming,
    }

    let retried = (async || {
        let request = request.try_clone().ok_or(Failure::Streaming)?;
        let reply = receive(client, request).await.map_err(Failure::Exchange)?;
        match reply.status {
            StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::BAD_GATEWAY
            | StatusCode::GATEWAY_TIMEOUT => Err(Failure::Reply(reply)),
            _ => Ok(reply),
        }
    })
    .retry(ExponentialBuilder::default().with_jitter())
    .when(|failure| match failure {
        Failure::Reply(_) => true,
        Failure::Exchange(error) => error.is_connect() || error.is_timeout() || error.is_body(),
        Failure::Streaming => false,
    })
    .adjust(|failure, proposed| {
        proposed.and_then(|delay| match failure {
            Failure::Reply(reply) => retry_after(&reply.headers).map_or(Some(delay), |wait| (wait <= Duration::from_secs(60)).then_some(wait)),
            _ => Some(delay),
        })
    })
    .await;
    match retried {
        Ok(reply) | Err(Failure::Reply(reply)) => Ok(reply),
        Err(Failure::Exchange(error)) => Err(error),
        Err(Failure::Streaming) => receive(client, request).await,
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

pub(crate) async fn exchange(call: &Call, builder: RequestBuilder) -> Result<(StatusCode, Bytes), VendorsError> {
    let (client, built) = builder.build_split();
    let request = built.map_err(|source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Token, source })?;
    response(call, client, request).await
}

pub(crate) async fn request(provider: Provider, builder: RequestBuilder) -> Result<(Call, StatusCode, HeaderMap, Bytes), VendorsError> {
    let (client, built) = builder.build_split();
    let request = built.map_err(sdk(provider, "build API request"))?;
    let call = Call::request(provider, request.url());
    let reply = answer(&call, &client, request).await?;
    Ok((call, reply.status, reply.headers, reply.body))
}

pub(crate) fn decode<T: DeserializeOwned>(call: Call, status: StatusCode, body: &[u8]) -> Result<T, VendorsError> {
    match status {
        status if status.is_success() => wire::read(body).map_err(|source| VendorsError::Undecoded { call, source }),
        status => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(body).into_owned() }),
    }
}

pub(crate) async fn requested<T: DeserializeOwned>(provider: Provider, builder: RequestBuilder) -> Result<T, VendorsError> {
    let (call, status, _, body) = request(provider, builder).await?;
    decode(call, status, &body)
}

pub(crate) async fn mutation<T: DeserializeOwned>(provider: Provider, builder: RequestBuilder) -> Result<(StatusCode, T), VendorsError> {
    let (call, status, _, body) = request(provider, builder).await.map_err(VendorsError::mutation)?;
    decode(call, status, &body).map(|value| (status, value)).map_err(VendorsError::mutation)
}

pub(crate) fn pages<'request, T: DeserializeOwned + 'request>(
    provider: Provider,
    client: &'request Client,
    authorization: Option<&'request HeaderValue>,
    mut first: Url,
    next: fn(&mut T) -> Option<String>,
) -> impl Stream<Item = Result<T, VendorsError>> + 'request {
    first.set_fragment(None);
    stream::try_unfold((Some(Ok(first)), HashSet::new(), (provider, client, authorization, next)), async |(url, mut seen, context)| {
        let (target, http, authorization_value, next_page) = context;
        let Some(url) = url.transpose()? else { return Ok(None) };
        let request = http.get(url.clone());
        let mut page = requested(
            target,
            match authorization_value {
                Some(credential) => request.header(AUTHORIZATION, credential.clone()),
                None => request,
            },
        )
        .await?;
        let following = next_page(&mut page).map(|link| {
            let mut followed = url.join(&link).map_err(sdk(target, "decode pagination link"))?;
            followed.set_fragment(None);
            (followed.origin() == url.origin()
                && followed.username().is_empty()
                && followed.password().is_none()
                && followed.path() == url.path()
                && seen.insert(url.clone())
                && !seen.contains(&followed))
            .then_some(followed)
            .ok_or_else(|| VendorsError::Pagination { provider: target, endpoint: url })
        });
        Ok(Some((page, (following, seen, context))))
    })
}

pub(crate) async fn collect_pages<T, Cursor: Clone + Ord>(
    provider: Provider,
    first: Cursor,
    mut read: impl AsyncFnMut(Cursor) -> Result<(Vec<Result<T, String>>, Result<Option<Cursor>, String>), VendorsError>,
) -> (Vec<T>, Vec<String>) {
    let mut values = Vec::new();
    let mut unresolved = Vec::new();
    let mut seen = BTreeSet::from([first.clone()]);
    let mut cursor = first;
    loop {
        let (rows, next) = match read(cursor).await {
            Ok(page) => page,
            Err(error) => {
                unresolved.push(error.to_string());
                break;
            }
        };
        rows.into_iter().for_each(|row| match row {
            Ok(value) => values.push(value),
            Err(error) => unresolved.push(error),
        });
        match next {
            Ok(None) => break,
            Ok(Some(next)) if seen.insert(next.clone()) => cursor = next,
            Ok(Some(_)) => {
                unresolved.push(format!("{provider} returned a repeated page cursor"));
                break;
            }
            Err(error) => {
                unresolved.push(error);
                break;
            }
        }
    }
    (values, unresolved)
}
