use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use azure_core::credentials::{Secret, TokenCredential};
use azure_core::error::ErrorKind;
use azure_core::http::headers::{AUTHORIZATION, HeaderName};
use azure_core::http::pager::{PagerContinuation, PagerResult, PagerState};
use azure_core::http::policies::Policy;
use azure_core::http::policies::auth::BearerTokenAuthorizationPolicy;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{ClientOptions, Context, Method, PageIterator, Pipeline, RawResponse, Request, RetryOptions, StatusCode, Url};
use futures::TryStreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana_document::wire::read;

use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Operation {
    Status(String),
    Location(String),
    Resource(String),
}

#[derive(Deserialize)]
struct Monitor {
    status: Option<PollerStatus>,
    properties: Option<Provisioning>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provisioning {
    provisioning_state: Option<PollerStatus>,
}

impl Operation {
    pub fn from_response(request: &Url, response: &RawResponse) -> Result<Option<Self>, VendorsError> {
        [
            (HeaderName::from_static("azure-asyncoperation"), Self::Status as fn(String) -> Self),
            (HeaderName::from_static("operation-location"), Self::Status),
            (HeaderName::from_static("location"), Self::Location),
        ]
        .into_iter()
        .find_map(|(header, operation)| response.headers().get_optional_str(&header).filter(|url| !url.is_empty()).map(|url| (operation, url)))
        .map(|(operation, location)| request.join(location).map(|url| operation(url.to_string())).map_err(sdk(Provider::Azure, "address the Azure operation")))
        .transpose()
    }

    pub async fn ready(&self, manager: &ResourceManager) -> Result<bool, VendorsError> {
        let location = match self {
            Self::Status(url) | Self::Location(url) | Self::Resource(url) => url,
        };
        let url = Url::parse(location).map_err(sdk(Provider::Azure, "address the Azure operation"))?;
        let response = manager.send(Request::new(url, Method::Get)).await.map_err(sdk(Provider::Azure, "read the Azure operation"))?;
        let state: Option<Monitor> = (!response.body().as_ref().is_empty()).then(|| read(response.body().as_ref())).transpose().map_err(sdk(Provider::Azure, "read the Azure operation status"))?;
        let status = state.as_ref().and_then(|state| match self {
            Self::Status(_) => state.status.clone(),
            Self::Location(_) | Self::Resource(_) => state.properties.as_ref().and_then(|properties| properties.provisioning_state.clone()).or_else(|| state.status.clone()),
        });
        match status {
            Some(PollerStatus::Succeeded) => Ok(true),
            Some(PollerStatus::Failed | PollerStatus::Canceled) =>
                Err(sdk(Provider::Azure, "complete the Azure operation")(format!("{location}: {status:?} {}", state.and_then(|state| state.error).unwrap_or(serde_json::Value::Null)))),
            Some(PollerStatus::InProgress | PollerStatus::UnknownValue(_)) => Ok(false),
            None if response.status() == StatusCode::Accepted => Ok(false),
            None if matches!(self, Self::Location(_)) => Ok(true),
            None => Err(sdk(Provider::Azure, "identify the Azure operation status")(format!("{location} returned no operation status"))),
        }
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ResourceManager {
    queries: Pipeline,
    mutations: Pipeline,
    bearer: Option<Secret>,
}

impl ResourceManager {
    pub fn authenticated(credential: Arc<dyn TokenCredential>) -> Self {
        let policy = BearerTokenAuthorizationPolicy::new(credential, ["https://management.azure.com/.default"]);
        Self::new(vec![Arc::new(policy)], None)
    }

    pub fn bearer(token: &str) -> Self { Self::new(Vec::new(), Some(Secret::new(token.to_owned()))) }

    fn new(auth: Vec<Arc<dyn Policy>>, bearer: Option<Secret>) -> Self {
        let pipeline = |options| Pipeline::new(option_env!("CARGO_PKG_NAME"), option_env!("CARGO_PKG_VERSION"), options, Vec::new(), auth.clone(), None);
        Self { queries: pipeline(ClientOptions::default()), mutations: pipeline(ClientOptions { retry: RetryOptions::none(), ..ClientOptions::default() }), bearer }
    }

    async fn exchange(&self, mut request: Request, context: &Context<'_>) -> azure_core::Result<RawResponse> {
        let url = request.url();
        let () = (url.scheme() == "https" && url.host_str() == Some("management.azure.com") && url.port_or_known_default() == Some(443) && url.username().is_empty() && url.password().is_none())
            .then_some(())
            .ok_or_else(|| azure_core::Error::with_message(ErrorKind::DataConversion, format!("invalid Azure Resource Manager endpoint {url}")))?;
        let operation = format!("{} {url}", request.method());
        if let Some(token) = &self.bearer {
            request.insert_header(AUTHORIZATION, format!("Bearer {}", token.secret()));
        }
        let pipeline = match request.method() {
            Method::Get | Method::Head => &self.queries,
            _ => &self.mutations,
        };
        pipeline.send(context, &mut request, None).await.map_err(|error| error.with_context_fn(|| operation))
    }

    pub(super) async fn send(&self, request: Request) -> azure_core::Result<RawResponse> { self.exchange(request, &Context::default()).await }

    async fn read<T: DeserializeOwned>(&self, url: &Url, context: &Context<'_>) -> azure_core::Result<T> {
        let sent = self.exchange(Request::new(url.clone(), Method::Get), context).await?;
        read(sent.body().as_ref()).map_err(|source| azure_core::Error::with_error(ErrorKind::DataConversion, source, format!("GET {url}")))
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, VendorsError> { self.read(&url, &Context::default()).await.map_err(sdk(Provider::Azure, "read Azure resource")) }

    pub(super) async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>, VendorsError> {
        match self.read(url, &Context::default()).await {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.http_status() == Some(StatusCode::NotFound) => Ok(None),
            Err(error) => Err(sdk(Provider::Azure, "observe Azure resource")(error)),
        }
    }

    pub(super) fn list<T: DeserializeOwned + Send + 'static>(&self, first: Url, next: fn(&mut T) -> Option<String>) -> impl TryStreamExt<Ok = T, Error = VendorsError> {
        let manager = self.clone();
        let seen = Arc::new(Mutex::new(HashSet::from([first.clone()])));
        PageIterator::new(
            move |state, options| {
                let (manager, first, seen) = (manager.clone(), first.clone(), Arc::clone(&seen));
                Box::pin(async move {
                    let url = match state {
                        PagerState::Initial => first,
                        PagerState::More(link) => Url::try_from(link)?,
                    };
                    let mut response: T = manager.read(&url, &options.context).await?;
                    let Some(link) = next(&mut response).filter(|link| !link.is_empty()) else {
                        return Ok(PagerResult::Done { response });
                    };
                    let continued = url.join(&link)?;
                    let invalid = || azure_core::Error::with_message(ErrorKind::DataConversion, format!("invalid or repeated Azure Resource Manager page link {continued} from {url}"));
                    if continued.origin() != url.origin() || !seen.lock().map_err(|_| invalid())?.insert(continued.clone()) {
                        return Err(invalid());
                    }
                    Ok(PagerResult::More { response, continuation: PagerContinuation::Link(continued) })
                })
            },
            None,
        )
        .map_err(sdk(Provider::Azure, "list Azure resources"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn resource(subscription: &str, segments: &[&str], version: &str) -> Result<Url, VendorsError> {
    let mut url = Url::parse("https://management.azure.com/").map_err(sdk(Provider::Azure, "address Azure Resource Manager"))?;
    url.path_segments_mut().map_err(|()| sdk(Provider::Azure, "form resource path")("expected an Azure resource URL"))?.pop_if_empty().extend(["subscriptions", subscription]).extend(segments);
    url.query_pairs_mut().append_pair("api-version", version);
    Ok(url)
}
