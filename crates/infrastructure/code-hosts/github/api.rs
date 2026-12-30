use core::{future::ready, ops::ControlFlow, pin::pin, time::Duration};
use std::io;

use futures::{Stream, TryStreamExt, stream};
use http::header::{ACCEPT, HeaderName, HeaderValue, LINK};
use http::{Method, StatusCode};
use jiff::Timestamp;
use parse_net::{Links, parse_link};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use url::Url;
use zirbana_accounts::http::{Client, Response, pages, parse};
use zirbana_accounts::{Provider, ProviderError};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Github;

const VERSION: [(HeaderName, HeaderValue); 2] =
    [(ACCEPT, HeaderValue::from_static("application/vnd.github+json")), (HeaderName::from_static("x-github-api-version"), HeaderValue::from_static("2026-03-10"))];

const UNNAMED_PAUSE: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct Listing<'call> {
    pub(super) path: &'call [&'call str],
    pub(super) filters: &'call [(&'call str, &'call str)] = &[],
}

#[derive(Debug, Clone)]
pub(super) struct Api(Client);

impl Api {
    pub(super) fn new(client: Client) -> Self { Self(client.with_headers(VERSION.into_iter().collect()).leaving_unnamed_limits()) }

    pub(super) fn at<'path>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<Self, ProviderError> { self.0.at(path).map(Self) }

    pub(super) fn fenced<F>(self, fence: impl Fn() -> F + Send + Sync + 'static) -> Self
    where F: Future<Output = io::Result<()>> + Send + 'static {
        Self(self.0.fenced(fence))
    }

    pub(super) async fn get<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>) -> Result<T, ProviderError> {
        decode(self.0.send(self.0.request(Method::GET, path)?).await?)
    }

    pub(super) async fn write<T: DeserializeOwned>(&self, method: Method, path: &[&str], body: &impl Serialize) -> Result<T, ProviderError> {
        let request = self.0.request(method, path.iter().copied())?.json(body);
        self.0.send(request).await.and_then(decode).map_err(ProviderError::mutation)
    }

    // --- [LISTINGS]

    pub(super) fn rows<'api, Page>(&'api self, Listing { path, filters }: Listing<'_>) -> impl Stream<Item = Result<Page::Item, ProviderError>> + use<'api, Page>
    where Page: DeserializeOwned + IntoIterator + 'api {
        let first = self.0.url(path.iter().copied()).map(|mut url| {
            url.query_pairs_mut().append_pair("per_page", "100").extend_pairs(filters);
            url
        });
        stream::once(ready(first)).map_ok(move |first| pages(PROVIDER, first, move |page| self.page::<Page>(page))).try_flatten()
    }

    pub(super) async fn find<Page>(&self, listing: Listing<'_>, select: impl Fn(Page::Item) -> ControlFlow<Option<Page::Item>>) -> Result<Option<Page::Item>, ProviderError>
    where Page: DeserializeOwned + IntoIterator {
        let mut selected = pin!(self.rows::<Page>(listing).try_filter_map(|row| ready(Ok(select(row).break_value()))));
        Ok(selected.try_next().await?.flatten())
    }

    async fn page<Page: DeserializeOwned>(&self, address: Url) -> Result<(Page, Result<Option<Url>, ProviderError>), ProviderError> {
        let response = self.0.send(self.0.to(Method::GET, address.as_str())?).await?;
        let next = self.following(&response);
        Ok((decode(response)?, next))
    }

    fn following(&self, response: &Response) -> Result<Option<Url>, ProviderError> {
        const OPERATION: &str = "read the link to the next page";
        let links = response.headers.get_all(LINK).iter().map(|header| parse_link(header.as_bytes())).collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, OPERATION))?;
        let next = links.iter().flat_map(Links::iter).find(|link| link.has_rel("next"));
        next.map(|link| str::from_utf8(link.target()).map_err(ProviderError::sdk(PROVIDER, OPERATION)).and_then(|address| self.0.within(address))).transpose()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode<T: DeserializeOwned>(response: Response) -> Result<T, ProviderError> {
    (!matches!(response.status, StatusCode::ACCEPTED | StatusCode::PARTIAL_CONTENT)).ok_or_else(|| ProviderError::incomplete(PROVIDER, &response.call))?;
    let limit = limit(&response);
    response.decode().map_err(|error| match error {
        ProviderError::Answered { call, status, after, codes, body } => ProviderError::Answered { call, status, after: after.or(limit), codes, body },
        error => error,
    })
}

fn limit(response: &Response) -> Option<Duration> {
    let number = |name: &str| response.headers.get(name)?.to_str().ok()?.parse::<i64>().ok();
    let spent = || number("x-ratelimit-remaining").filter(|left| *left == 0).and_then(|_| Timestamp::from_second(number("x-ratelimit-reset")?).ok());
    let reset = || spent().map(|reset| Duration::try_from(reset.duration_since(Timestamp::now())).unwrap_or_default());
    match response.status {
        StatusCode::TOO_MANY_REQUESTS => reset().or(Some(UNNAMED_PAUSE)),
        StatusCode::FORBIDDEN => reset().or_else(|| exceeds_secondary_limit(response).then_some(UNNAMED_PAUSE)),
        _ => None,
    }
}

fn exceeds_secondary_limit(response: &Response) -> bool {
    #[derive(Deserialize)]
    struct Refusal {
        documentation_url: String,
    }
    parse::<Refusal>(&response.body).is_ok_and(|refusal| refusal.documentation_url.ends_with("secondary-rate-limits"))
}
