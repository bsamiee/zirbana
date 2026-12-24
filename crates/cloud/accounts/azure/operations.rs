use azure_core::http::headers::HeaderName;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, RawResponse, Request, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Client, PROVIDER};
use crate::errors::ProviderError;
use crate::http::{parse, retry_after};
use crate::provider::{Operation, Progress};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Monitor {
    Status,
    Location,
    Resource,
}

impl Monitor {
    const fn state(self) -> &'static str {
        match self {
            Self::Status => "/status",
            Self::Location | Self::Resource => "/properties/provisioningState",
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
        (url.origin() == request.origin() && url.username().is_empty() && url.password().is_none())
            .then_some(())
            .ok_or_else(|| PROVIDER.refuse(&url, "the monitor URL is outside the Resource Manager endpoint"))?;
        let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
        if let (None, Some(version)) = (version(&url), version(request)) {
            url.query_pairs_mut().append_pair("api-version", &version);
        }
        return Ok(Some(followed(monitor, url)));
    }
    match method {
        Method::Put | Method::Patch => {
            let state = state(response, Monitor::Resource, request)?;
            Ok((state.is_some_and(|(state, _)| is_pending(&state)) || response.status() == StatusCode::Accepted).then(|| followed(Monitor::Resource, request.clone())))
        }
        _ if response.status() == StatusCode::Accepted => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        _ => Ok(None),
    }
}

impl Client {
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match self.poll(operation).await {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(Progress::Expired),
            progress => progress,
        }
    }

    async fn poll(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let (monitor, link) = operation.receipt::<(Monitor, String)>(PROVIDER)?;
        let url = Url::parse(&link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        let response = self.send(Request::new(url.clone(), Method::Get)).await?;
        let pending = Progress::Pending { after: retry_after(|name| response.headers().get_optional_str(&HeaderName::from_static(name))) };
        match (state(&response, monitor, &url)?, response.status(), monitor) {
            (Some((PollerStatus::Succeeded, _)), ..) | (_, StatusCode::NoContent, _) => Ok(Progress::Finished),
            (Some((PollerStatus::Failed | PollerStatus::Canceled, reason)), ..) => Ok(Progress::Failed { reason }),
            (Some((state, _)), ..) if is_pending(&state) => Ok(pending),
            (None, StatusCode::Accepted, _) => Ok(pending),
            (None, _, Monitor::Location) => Ok(Progress::Finished),
            (None, _, Monitor::Resource) if !response.body().is_empty() => Ok(Progress::Finished),
            (state, ..) => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("the state of {url} is {state:?}"))),
        }
    }
}

fn state(response: &RawResponse, monitor: Monitor, url: &Url) -> Result<Option<(PollerStatus, String)>, ProviderError> {
    let body = response.body().as_ref();
    let report = (!body.is_empty()).then(|| parse::<Value>(body)).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Azure operation"))?.unwrap_or_default();
    let unreadable = |stated: &Value| ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{url} returned an unreadable status: {stated}"));
    let stated = report.pointer(monitor.state()).filter(|stated| !stated.is_null()).map(|stated| stated.as_str().ok_or_else(|| unreadable(stated))).transpose()?;
    Ok(stated.filter(|stated| !stated.is_empty()).map(|stated| (PollerStatus::from(stated), format!("it ended as {stated}: {}", report.get("error").unwrap_or(&Value::Null)))))
}

#[must_use]
pub const fn is_pending(status: &PollerStatus) -> bool { matches!(status, PollerStatus::InProgress | PollerStatus::UnknownValue(_)) }
