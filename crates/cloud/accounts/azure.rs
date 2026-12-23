use core::error;
use std::collections::HashSet;
use std::env;
use std::sync::{Arc, Mutex, PoisonError};

use azure_core::credentials::{Secret, TokenCredential};
use azure_core::error::ErrorKind;
use azure_core::http::headers::{AUTHORIZATION, HeaderName, IF_MATCH};
use azure_core::http::pager::{PagerContinuation, PagerResult, PagerState};
use azure_core::http::policies::Policy;
use azure_core::http::policies::auth::BearerTokenAuthorizationPolicy;
use azure_core::http::request::options::ClientRequestId;
use azure_core::http::{ClientOptions, Context, Method, PageIterator, Pipeline, RawResponse, Request, RetryOptions, StatusCode, Transport, Url};
use azure_identity::{ClientSecretCredential, DeveloperToolsCredential, ManagedIdentityCredential, WorkloadIdentityCredential};
use futures::{Stream, TryStreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::http::parse;
use crate::provider::Provider;

// --- [MODULES] -------------------------------------------------------------------------

mod operations;
mod resources;

pub use operations::{Operation, is_pending};
pub use resources::{COMPUTE_API, DISK_API, InterfaceAddress, NETWORK_API, NetworkInterface, Page, Reference, Resource, Revision, Sku, identified_url, resource_url};

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: &str = "https://management.azure.com/";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(&'credential str),
    ClientSecret { tenant: &'credential str, client: &'credential str, secret: &'credential str },
    Environment,
}

#[derive(Debug, Clone)]
pub struct Client {
    queries: Pipeline,
    mutations: Pipeline,
    bearer: Option<Secret>,
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let provider: Arc<dyn TokenCredential> = match credential {
            Credential::AccessToken(token) => return Self::new(Vec::new(), Some(Secret::new(token.to_owned()))),
            Credential::ClientSecret { tenant, client, secret } =>
                ClientSecretCredential::new(tenant, client.to_owned(), Secret::new(secret.to_owned()), None).map_err(ProviderError::sdk(Provider::Azure, "build client credential"))?,
            Credential::Environment => environment()?,
        };
        let policy = BearerTokenAuthorizationPolicy::new(provider, [format!("{ENDPOINT}.default")]);
        Self::new(vec![Arc::new(policy)], None)
    }

    fn new(auth: Vec<Arc<dyn Policy>>, bearer: Option<Secret>) -> Result<Self, ProviderError> {
        let transport = Transport::new(Arc::new(crate::http::client()?));
        let pipeline = |retry, policies| Pipeline::new(None, None, ClientOptions { transport: Some(transport.clone()), retry, ..ClientOptions::default() }, Vec::new(), policies, None);
        Ok(Self { queries: pipeline(RetryOptions::default(), auth.clone()), mutations: pipeline(RetryOptions::none(), auth), bearer })
    }

    async fn exchange(&self, mut request: Request, context: &Context<'_>) -> azure_core::Result<RawResponse> {
        let url = request.url();
        validate_endpoint(url)?;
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

    pub async fn send(&self, request: Request) -> azure_core::Result<RawResponse> { self.exchange(request, &Context::default()).await }

    pub async fn mutate(
        &self,
        operation: &'static str,
        method: Method,
        url: &Url,
        revision: Option<Revision<'_>>,
        attempt: Option<Uuid>,
        body: Option<&impl Serialize>,
    ) -> Result<RawResponse, ProviderError> {
        validate_endpoint(url).map_err(ProviderError::sdk(Provider::Azure, operation))?;
        let mut request = Request::new(url.clone(), method);
        match revision {
            Some(Revision::New) => request.insert_header(HeaderName::from_static("if-none-match"), "*"),
            Some(Revision::Match(etag)) => request.insert_header(IF_MATCH, etag.to_owned()),
            None => {}
        }
        body.map(|body| request.set_json(body)).transpose().map_err(ProviderError::sdk(Provider::Azure, "encode the ARM resource change"))?;
        let context = match attempt {
            Some(attempt) => Context::new().with_value(ClientRequestId::new(attempt.to_string())),
            None => Context::new(),
        };
        self.exchange(request, &context).await.map_err(ProviderError::sdk(Provider::Azure, operation)).map_err(ProviderError::mutation)
    }

    async fn read<T: DeserializeOwned>(&self, url: &Url, context: &Context<'_>) -> azure_core::Result<T> {
        let sent = self.exchange(Request::new(url.clone(), Method::Get), context).await?;
        parse(sent.body().as_ref()).map_err(|source| azure_core::Error::with_error(ErrorKind::DataConversion, source, format!("GET {url}")))
    }

    pub async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, ProviderError> {
        self.read(&url, &Context::default()).await.map_err(ProviderError::sdk(Provider::Azure, "read Azure resource"))
    }

    pub async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>, ProviderError> {
        match self.read(url, &Context::default()).await {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.http_status() == Some(StatusCode::NotFound) => Ok(None),
            Err(error) => Err(ProviderError::sdk(Provider::Azure, "observe Azure resource")(error)),
        }
    }

    pub fn list<T: DeserializeOwned + Send + 'static>(&self, first: Url, next: fn(&mut T) -> Option<String>) -> impl Stream<Item = Result<T, ProviderError>> {
        let client = self.clone();
        let seen = Arc::new(Mutex::new(HashSet::from([first.clone()])));
        PageIterator::new(
            move |state, options| {
                let (client, first, seen) = (client.clone(), first.clone(), Arc::clone(&seen));
                Box::pin(async move {
                    let url = match state {
                        PagerState::Initial => first,
                        PagerState::More(link) => Url::try_from(link)?,
                    };
                    let mut response: T = client.read(&url, &options.context).await?;
                    let Some(link) = next(&mut response).map(|link| link.trim().to_owned()).filter(|link| !link.is_empty()) else {
                        return Ok(PagerResult::Done { response });
                    };
                    let continued = url.join(&link)?;
                    let invalid = || azure_core::Error::with_message(ErrorKind::DataConversion, format!("invalid or repeated Azure Resource Manager page link {continued} from {url}"));
                    (same_origin(&continued, &url) && seen.lock().unwrap_or_else(PoisonError::into_inner).insert(continued.clone())).then_some(()).ok_or_else(invalid)?;
                    Ok(PagerResult::More { response, continuation: PagerContinuation::Link(continued) })
                })
            },
            None,
        )
        .map_err(ProviderError::sdk(Provider::Azure, "list Azure resources"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn environment() -> Result<Arc<dyn TokenCredential>, ProviderError> {
    Ok(match () {
        () if env::var_os("AZURE_FEDERATED_TOKEN_FILE").is_some() => WorkloadIdentityCredential::new(None).map_err(ProviderError::sdk(Provider::Azure, "use workload identity"))?,
        () if ["IDENTITY_ENDPOINT", "MSI_ENDPOINT"].into_iter().any(|name| env::var_os(name).is_some())
            || env::var("AZURE_TOKEN_CREDENTIALS").is_ok_and(|value| value.eq_ignore_ascii_case("ManagedIdentityCredential")) =>
            ManagedIdentityCredential::new(None).map_err(ProviderError::sdk(Provider::Azure, "use managed identity"))?,
        () => DeveloperToolsCredential::new(None).map_err(ProviderError::sdk(Provider::Azure, "use Azure developer credentials"))?,
    })
}

fn same_origin(left: &Url, right: &Url) -> bool { left.origin() == right.origin() && left.username().is_empty() && left.password().is_none() }

fn validate_endpoint(url: &Url) -> azure_core::Result<()> {
    Url::parse(ENDPOINT)
        .is_ok_and(|endpoint| same_origin(url, &endpoint))
        .ok_or_else(|| azure_core::Error::with_message(ErrorKind::DataConversion, format!("invalid Azure Resource Manager endpoint {url}")))
}

pub(crate) fn error_status(source: &(dyn error::Error + 'static)) -> Option<reqwest::StatusCode> {
    source.downcast_ref::<azure_core::Error>()?.http_status().map(u16::from).and_then(|status| reqwest::StatusCode::from_u16(status).ok())
}

pub(crate) fn error_code(source: &(dyn error::Error + 'static)) -> Option<String> {
    match source.downcast_ref::<azure_core::Error>()?.kind() {
        ErrorKind::HttpResponse { error_code, .. } => error_code.clone(),
        _ => None,
    }
}

pub(crate) fn is_unsent(source: &(dyn error::Error + 'static)) -> bool {
    source.downcast_ref::<azure_core::Error>().is_some_and(|error| matches!(error.kind(), ErrorKind::Connection | ErrorKind::Credential))
}
