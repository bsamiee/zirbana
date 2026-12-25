use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

use super::{Client, PROVIDER};
use crate::errors::{ProviderError, present};
use crate::http::{Response, parse};
use crate::provider::{Operation, Progress};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct Report {
    status: Option<PollerStatus>,
    properties: Option<Provisioning>,
    #[serde(default)]
    error: Value,
}

impl Report {
    fn of(response: &Response) -> Result<Self, ProviderError> {
        if response.body.is_empty() { Ok(Self::default()) } else { parse(&response.body).map_err(ProviderError::sdk(PROVIDER, "decode the Azure operation")) }
    }

    fn state(&self) -> Option<&PollerStatus> { self.status.as_ref().or_else(|| self.properties.as_ref()?.provisioning_state.as_ref()) }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provisioning {
    provisioning_state: Option<PollerStatus>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn started(method: Method, response: &Response) -> Result<Option<Operation>, ProviderError> {
    let request = &*response.call.endpoint;
    let header = |name| response.headers.get(name)?.to_str().ok().map(str::trim).filter(|link| !link.is_empty());
    let followed = |url: &Url| Some(Operation::new(PROVIDER, url.as_str().into()));
    if let Some(link) = ["azure-asyncoperation", "operation-location", "location"].into_iter().find_map(header) {
        let mut url = request.join(link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
        if let (None, Some(version)) = (version(&url), version(request)) {
            url.query_pairs_mut().append_pair("api-version", &version);
        }
        return Ok(followed(&url));
    }
    let is_accepted = response.status == StatusCode::ACCEPTED;
    match method {
        Method::Put | Method::Patch if is_accepted || Report::of(response)?.state().is_some_and(is_pending) => Ok(followed(request)),
        _ if is_accepted => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        _ => Ok(None),
    }
}

impl Client {
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let url = Url::parse(&operation.receipt::<String>(PROVIDER)?).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        let Some(response) = present(self.read(url).await)? else { return Ok(Progress::Expired) };
        let report = Report::of(&response)?;
        Ok(match report.state() {
            Some(state @ (PollerStatus::Failed | PollerStatus::Canceled)) => Progress::Failed { reason: format!("it ended as {state:?}: {}", report.error) },
            Some(state) if is_pending(state) => Progress::Pending { after: response.retry_after() },
            None if response.status == StatusCode::ACCEPTED => Progress::Pending { after: response.retry_after() },
            Some(_) | None => Progress::Finished,
        })
    }
}

#[must_use]
pub const fn is_pending(status: &PollerStatus) -> bool { matches!(status, PollerStatus::InProgress | PollerStatus::UnknownValue(_)) }
