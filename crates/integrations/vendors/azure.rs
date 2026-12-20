use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use azure_core::credentials::{Secret, TokenCredential};
use azure_core::error::ErrorKind;
use azure_core::http::headers::{AUTHORIZATION, HeaderName, IF_MATCH};
use azure_core::http::pager::{PagerContinuation, PagerResult, PagerState};
use azure_core::http::policies::Policy;
use azure_core::http::policies::auth::BearerTokenAuthorizationPolicy;
use azure_core::http::poller::PollerStatus;
use azure_core::http::request::options::ClientRequestId;
use azure_core::http::{ClientOptions, Context, Method, PageIterator, Pipeline, RawResponse, Request, RetryOptions, StatusCode, Transport, Url};
use futures::TryStreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_document::wire::read;

use crate::account::Provider;
use crate::error::{VendorsError, sdk};

pub(crate) mod compute;
pub(crate) mod network;

pub(crate) const COMPUTE_API: &str = "2026-04-01";
pub(crate) const DISK_API: &str = "2026-03-02";
pub(crate) const NETWORK_API: &str = "2026-03-01";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Resource<P> {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub location: Option<String>,
    pub etag: Option<String>,
    pub tags: Option<BTreeMap<String, String>>,
    pub properties: Option<P>,
    pub sku: Option<Sku>,
    #[serde(default)]
    pub zones: Vec<String>,
    pub managed_by: Option<String>,
    #[serde(default)]
    pub managed_by_extended: Vec<String>,
}

impl<P> Resource<P> {
    pub(crate) fn tag(&self, tag: &str) -> Option<&str> { self.tags.as_ref()?.iter().find_map(|(key, value)| key.eq_ignore_ascii_case(tag).then_some(value.as_str())) }
}

#[derive(Deserialize)]
pub(crate) struct Reference {
    pub id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Sku {
    pub name: Option<String>,
    pub tier: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Page<T> {
    pub value: Vec<T>,
    pub next_link: Option<String>,
}

pub(crate) enum Revision<'revision> {
    New,
    Match(&'revision str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AzureOperation {
    Status(String),
    Location(String),
    Resource(String),
}

impl core::fmt::Display for AzureOperation {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let locator = match self {
            Self::Status(url) | Self::Location(url) | Self::Resource(url) => url,
        };
        f.write_str(locator)
    }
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

impl AzureOperation {
    pub(crate) fn from_response(request: &Url, response: &RawResponse) -> Result<Option<Self>, VendorsError> {
        let status = ["azure-asyncoperation", "operation-location"].into_iter().find_map(|name| response.headers().get_optional_str(&HeaderName::from_static(name)).filter(|link| !link.is_empty()));
        let location = response.headers().get_optional_str(&HeaderName::from_static("location")).filter(|link| !link.is_empty());
        let monitor = status
            .or(location)
            .map(|link| {
                let mut url = request.join(link).map_err(sdk(Provider::Azure, "address the Azure operation"))?;
                (url.origin() == request.origin()).then_some(()).ok_or_else(|| sdk(Provider::Azure, "address the Azure operation")("the monitor changed the Resource Manager origin"))?;
                let version = request.query_pairs().find_map(|(name, version)| (name == "api-version").then_some(version));
                if let Some(version) = version.filter(|_| !url.query_pairs().any(|(name, _)| name == "api-version")) {
                    url.query_pairs_mut().append_pair("api-version", &version);
                }
                Ok(match status {
                    Some(_) => Self::Status(url.to_string()),
                    None => Self::Location(url.to_string()),
                })
            })
            .transpose()?;
        let running = response.status() == StatusCode::Accepted
            || read::<Monitor>(response.body().as_ref()).ok().and_then(|operation| operation.properties?.provisioning_state).is_some_and(|state| in_progress(&state));
        Ok(monitor.or_else(|| running.then(|| Self::Resource(request.to_string()))))
    }

    pub(crate) async fn ready(&self, manager: &ResourceManager) -> Result<bool, VendorsError> {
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
            Some(progress) if in_progress(&progress) => Ok(false),
            None if response.status() == StatusCode::Accepted => Ok(false),
            None if matches!(self, Self::Location(_)) => Ok(true),
            _ => Err(sdk(Provider::Azure, "identify the Azure operation status")(format!("{location} returned status {status:?}"))),
        }
    }
}

fn in_progress(status: &PollerStatus) -> bool {
    match status {
        PollerStatus::InProgress => true,
        PollerStatus::UnknownValue(state) => matches!(state.as_str(), "Accepted" | "Creating" | "Updating" | "Deleting" | "Running"),
        _ => false,
    }
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct ResourceManager {
    queries: Pipeline,
    mutations: Pipeline,
    bearer: Option<Secret>,
    catalogs: Arc<Catalogs>,
}

#[derive(Debug, Default)]
struct Catalogs {
    compute: Mutex<BTreeMap<(String, String), Arc<OnceCell<Arc<Vec<crate::capacity::azure::ResourceSku>>>>>>,
}

impl ResourceManager {
    pub(crate) fn authenticated(credential: Arc<dyn TokenCredential>) -> Result<Self, VendorsError> {
        let policy = BearerTokenAuthorizationPolicy::new(credential, ["https://management.azure.com/.default"]);
        Self::new(vec![Arc::new(policy)], None)
    }

    pub(crate) fn bearer(token: &str) -> Result<Self, VendorsError> { Self::new(Vec::new(), Some(Secret::new(token.to_owned()))) }

    fn new(auth: Vec<Arc<dyn Policy>>, bearer: Option<Secret>) -> Result<Self, VendorsError> {
        let transport = Transport::new(Arc::new(crate::http::client()?));
        let pipeline = |retry, policies| Pipeline::new(None, None, ClientOptions { transport: Some(transport.clone()), retry, ..ClientOptions::default() }, Vec::new(), policies, None);
        Ok(Self { queries: pipeline(RetryOptions::default(), auth.clone()), mutations: pipeline(RetryOptions::none(), auth), bearer, catalogs: Arc::default() })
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

    pub(crate) async fn mutate(
        &self,
        operation: &'static str,
        method: Method,
        url: &Url,
        revision: Option<Revision<'_>>,
        attempt: Option<Uuid>,
        body: Option<&impl Serialize>,
    ) -> Result<RawResponse, VendorsError> {
        let mut request = Request::new(url.clone(), method);
        match revision {
            Some(Revision::New) => request.insert_header(HeaderName::from_static("if-none-match"), "*"),
            Some(Revision::Match(etag)) => request.insert_header(IF_MATCH, etag.to_owned()),
            None => {}
        }
        body.map(|body| request.set_json(body)).transpose().map_err(sdk(Provider::Azure, "encode the ARM resource change"))?;
        let context = match attempt {
            Some(attempt) => Context::new().with_value(ClientRequestId::new(attempt.to_string())),
            None => Context::new(),
        };
        self.exchange(request, &context).await.map_err(sdk(Provider::Azure, operation)).map_err(VendorsError::mutation)
    }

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

    pub(crate) async fn skus(&self, subscription: &str, region: &str) -> Result<Arc<Vec<crate::capacity::azure::ResourceSku>>, VendorsError> {
        let key = (subscription.to_ascii_lowercase(), region.to_ascii_lowercase());
        let slot = Arc::clone(self.catalogs.compute.lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_default());
        slot.get_or_try_init(async || {
            let mut url = resource(subscription, &["providers", "Microsoft.Compute", "skus"], "2021-07-01")?;
            url.query_pairs_mut().append_pair("$filter", &format!("location eq '{}'", region.to_ascii_lowercase().replace('\'', "''")));
            self.list(url, |page: &mut Page<crate::capacity::azure::ResourceSku>| page.next_link.take())
                .map_ok(|page| futures::stream::iter(page.value.into_iter().map(Ok::<_, VendorsError>)))
                .try_flatten()
                .try_collect::<Vec<_>>()
                .await
                .map(Arc::new)
        })
        .await
        .cloned()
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

pub(crate) fn arm(subscription: &str, identifier: &str, namespace: &str, kind: &str, version: &str) -> Result<Url, VendorsError> {
    let parts = identifier.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["", subscriptions, actual_subscription, groups, group, providers, actual_namespace, actual_kind, name]
            if subscriptions.eq_ignore_ascii_case("subscriptions")
                && groups.eq_ignore_ascii_case("resourceGroups")
                && providers.eq_ignore_ascii_case("providers")
                && actual_subscription.eq_ignore_ascii_case(subscription)
                && actual_namespace.eq_ignore_ascii_case(namespace)
                && actual_kind.eq_ignore_ascii_case(kind)
                && !matches!(*group, "" | "." | "..")
                && !matches!(*name, "" | "." | "..") =>
            resource(actual_subscription, &[groups, group, providers, actual_namespace, actual_kind, name], version),
        _ => Err(sdk(Provider::Azure, "resolve the ARM resource ID")(format!("{identifier} does not identify a {namespace}/{kind} resource in subscription {subscription}"))),
    }
}
