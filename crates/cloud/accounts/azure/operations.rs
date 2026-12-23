use azure_core::http::headers::HeaderName;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, RawResponse, Request, StatusCode, Url};
use serde::{Deserialize, Serialize};

use super::{Client, PROVIDER};
use crate::errors::ProviderError;
use crate::http::parse;
use crate::provider::{Operation, Progress};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Monitor {
    Status,
    Location,
    Resource,
}

#[derive(Default, Deserialize)]
struct Report {
    status: Option<PollerStatus>,
    properties: Option<Provisioning>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provisioning {
    provisioning_state: Option<PollerStatus>,
}

impl Report {
    fn state(self, url: &Url) -> Result<Option<PollerStatus>, ProviderError> {
        match self.status.or_else(|| self.properties?.provisioning_state) {
            Some(PollerStatus::Failed | PollerStatus::Canceled) => Err(ProviderError::sdk(PROVIDER, "complete the Azure operation")(format!("{url} failed: {}", self.error.unwrap_or_default()))),
            state => Ok(state),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn started(method: Method, request: &Url, response: &RawResponse) -> Result<Option<Operation>, ProviderError> {
    let header = |name| response.headers().get_optional_str(&HeaderName::from_static(name)).map(str::trim).filter(|link| !link.is_empty());
    let followed = |monitor, url: Url| Operation::new(PROVIDER, serde_json::json!((monitor, url.as_str())));
    let status = header("azure-asyncoperation").or_else(|| header("operation-location")).map(|link| (Monitor::Status, link));
    if let Some((monitor, link)) = status.or_else(|| header("location").map(|link| (Monitor::Location, link))) {
        let mut url = request.join(link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
        if let (None, Some(version)) = (version(&url), version(request)) {
            url.query_pairs_mut().append_pair("api-version", &version);
        }
        return Ok(Some(followed(monitor, url)));
    }
    match method {
        Method::Put | Method::Patch => parse::<Report>(response.body().as_ref()).unwrap_or_default().state(request).map(|_| Some(followed(Monitor::Resource, request.clone()))),
        _ if response.status() == StatusCode::Accepted => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        _ => Ok(None),
    }
}

impl Client {
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match self.is_finished(operation).await {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(Progress::Expired),
            finished => finished.map(Progress::from),
        }
    }

    async fn is_finished(&self, operation: &Operation) -> Result<bool, ProviderError> {
        let (monitor, link) = operation.receipt::<(Monitor, String)>(PROVIDER)?;
        let url = Url::parse(&link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        let response = self.send(Request::new(url.clone(), Method::Get)).await?;
        let body = response.body().as_ref();
        let report = (!body.is_empty()).then(|| parse::<Report>(body)).transpose().map_err(ProviderError::sdk(PROVIDER, "read the Azure operation"))?.unwrap_or_default();
        match (report.state(&url)?, response.status(), monitor) {
            (_, StatusCode::NoContent, Monitor::Status | Monitor::Location) | (Some(PollerStatus::Succeeded), ..) => Ok(true),
            (Some(state), ..) if is_pending(&state) => Ok(false),
            (None, StatusCode::Accepted, _) => Ok(false),
            (None, _, Monitor::Location | Monitor::Resource) => Ok(true),
            (state, ..) => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("the state of {url} is {state:?}"))),
        }
    }
}

#[must_use]
pub fn is_pending(status: &PollerStatus) -> bool {
    match status {
        PollerStatus::InProgress => true,
        PollerStatus::UnknownValue(state) => ["Accepted", "Creating", "Updating", "Deleting", "NotStarted", "Running"].iter().any(|pending| state.eq_ignore_ascii_case(pending)),
        _ => false,
    }
}
