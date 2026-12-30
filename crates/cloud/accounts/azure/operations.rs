use azure_core::http::poller::PollerStatus;
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

use super::PROVIDER;
use crate::errors::ProviderError;
use crate::http::{Response, parse};
use crate::operations::{Operation, Progress};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct OperationResponse {
    status: Option<PollerStatus>,
    #[serde(default)]
    properties: Value,
    #[serde(default)]
    error: Value,
}

impl OperationResponse {
    fn of(response: &Response) -> Result<Self, ProviderError> {
        if response.body.is_empty() { Ok(Self::default()) } else { parse(&response.body).map_err(ProviderError::sdk(PROVIDER, "decode the Azure operation")) }
    }

    fn state(&self) -> Option<PollerStatus> { self.status.clone().or_else(|| provisioning(&self.properties)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn started(method: &Method, response: &Response) -> Result<Option<Operation>, ProviderError> {
    let request = &*response.call.endpoint;
    let header = |name| response.headers.get(name)?.to_str().ok().map(str::trim).filter(|link| !link.is_empty());
    let address = match (["azure-asyncoperation", "operation-location", "location"].into_iter().find_map(header), method, response.status) {
        (Some(link), ..) => Some(monitor(request, link)?),
        (None, &Method::PUT | &Method::PATCH, StatusCode::ACCEPTED) => Some(request.clone()),
        (None, &Method::PUT | &Method::PATCH, _) => OperationResponse::of(response)?.state().as_ref().is_some_and(is_pending).then(|| request.clone()),
        (None, _, StatusCode::ACCEPTED) => return Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        (None, ..) => None,
    };
    Ok(address.map(|url| Operation::new(PROVIDER, url.as_str().into())))
}

pub(super) fn progress(response: &Response) -> Result<Progress, ProviderError> {
    let report = OperationResponse::of(response)?;
    Ok(match report.state() {
        Some(state @ (PollerStatus::Failed | PollerStatus::Canceled)) => Progress::Failed { reason: format!("it ended as {state:?}: {}", report.error) },
        state if state.as_ref().map_or(response.status == StatusCode::ACCEPTED, is_pending) => Progress::Pending { after: response.retry_after() },
        _ => Progress::Finished,
    })
}

pub(super) fn provisioning(properties: &Value) -> Option<PollerStatus> { PollerStatus::deserialize(properties.get("provisioningState")?).ok() }

#[must_use]
pub const fn is_pending(status: &PollerStatus) -> bool { matches!(status, PollerStatus::InProgress | PollerStatus::UnknownValue(_)) }

#[must_use]
pub fn failure(state: Option<&PollerStatus>) -> Option<String> {
    state.filter(|state| matches!(state, PollerStatus::Failed | PollerStatus::Canceled)).map(|state| format!("its provisioning ended as {state:?}"))
}

fn monitor(request: &Url, link: &str) -> Result<Url, ProviderError> {
    let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
    let mut url = request.join(link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
    if let (None, Some(version)) = (version(&url), version(request)) {
        url.query_pairs_mut().append_pair("api-version", &version);
    }
    Ok(url)
}
