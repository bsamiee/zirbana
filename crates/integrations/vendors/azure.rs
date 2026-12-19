use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use azure_core::credentials::{Secret, TokenCredential};
use azure_core::error::ErrorKind;
use azure_core::http::headers::AUTHORIZATION;
use azure_core::http::pager::{PagerContinuation, PagerResult, PagerState};
use azure_core::http::policies::auth::BearerTokenAuthorizationPolicy;
use azure_core::http::{ClientOptions, Context, Method, PageIterator, Pipeline, Request, Url};
use futures::TryStreamExt;
use serde::de::DeserializeOwned;
use zirbana_document::read;

use crate::{Provider, VendorsError, sdk};

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct ResourceManager {
    pipeline: Pipeline,
    bearer: Option<Secret>,
}

impl ResourceManager {
    pub(super) fn authenticated(credential: Arc<dyn TokenCredential>) -> Self {
        let policy = BearerTokenAuthorizationPolicy::new(credential, ["https://management.azure.com/.default"]);
        let pipeline = Pipeline::new(option_env!("CARGO_PKG_NAME"), option_env!("CARGO_PKG_VERSION"), ClientOptions::default(), vec![], vec![Arc::new(policy)], None);
        Self { pipeline, bearer: None }
    }

    pub(super) fn bearer(token: &str) -> Self {
        let pipeline = Pipeline::new(option_env!("CARGO_PKG_NAME"), option_env!("CARGO_PKG_VERSION"), ClientOptions::default(), vec![], vec![], None);
        Self { pipeline, bearer: Some(Secret::new(token.to_owned())) }
    }

    async fn read<T: DeserializeOwned>(&self, url: &Url, context: &Context<'_>) -> azure_core::Result<T> {
        let mut request = Request::new(url.clone(), Method::Get);
        if let Some(token) = &self.bearer {
            request.insert_header(AUTHORIZATION, format!("Bearer {}", token.secret()));
        }
        let sent = self.pipeline.send(context, &mut request, None).await.map_err(|error| error.with_context_fn(|| format!("GET {url}")))?;
        read(sent.body().as_ref()).map_err(|source| azure_core::Error::with_error(ErrorKind::DataConversion, source, format!("GET {url}")))
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, VendorsError> { self.read(&url, &Context::default()).await.map_err(sdk(Provider::Azure, "read Azure resource")) }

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
