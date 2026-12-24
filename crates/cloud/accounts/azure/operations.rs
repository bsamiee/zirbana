use azure_core::http::headers::HeaderName;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, RawResponse, Request, StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

use super::{Client, PROVIDER, decode};
use crate::errors::ProviderError;
use crate::http::retry_after;
use crate::provider::{Operation, Progress};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct Report {
    status: Option<String>,
    properties: Option<Provisioning>,
    #[serde(default)]
    error: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provisioning {
    provisioning_state: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn started(method: Method, request: &Url, response: &RawResponse) -> Result<Option<Operation>, ProviderError> {
    let header = |name| response.headers().get_optional_str(&HeaderName::from_static(name)).map(str::trim).filter(|link| !link.is_empty());
    let followed = |url: &Url| Some(Operation::new(PROVIDER, url.as_str().into()));
    if let Some(link) = ["azure-asyncoperation", "operation-location", "location"].into_iter().find_map(header) {
        let mut url = request.join(link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        (url.origin() == request.origin() && url.username().is_empty() && url.password().is_none())
            .then_some(())
            .ok_or_else(|| PROVIDER.refuse(&url, "the monitor URL is outside the Resource Manager endpoint"))?;
        let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
        if let (None, Some(version)) = (version(&url), version(request)) {
            url.query_pairs_mut().append_pair("api-version", &version);
        }
        return Ok(followed(&url));
    }
    let is_accepted = response.status() == StatusCode::Accepted;
    match method {
        Method::Put | Method::Patch if is_accepted || state(response)?.is_some_and(|(state, _)| is_pending(&state)) => Ok(followed(request)),
        Method::Put | Method::Patch => Ok(None),
        _ if is_accepted => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        _ => Ok(None),
    }
}

impl Client {
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let url = Url::parse(&operation.receipt::<String>(PROVIDER)?).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        let response = match self.send(Request::new(url, Method::Get)).await {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => return Ok(Progress::Expired),
            response => response?,
        };
        Ok(match state(&response)? {
            Some((PollerStatus::Failed | PollerStatus::Canceled, reason)) => Progress::Failed { reason },
            Some((state, _)) if is_pending(&state) => pending(&response),
            None if response.status() == StatusCode::Accepted => pending(&response),
            Some(_) | None => Progress::Finished,
        })
    }
}

fn pending(response: &RawResponse) -> Progress { Progress::Pending { after: retry_after(|name| response.headers().get_optional_str(&HeaderName::from_static(name))) } }

fn state(response: &RawResponse) -> Result<Option<(PollerStatus, String)>, ProviderError> {
    let Report { status, properties, error } = if response.body().is_empty() { Report::default() } else { decode(response)? };
    let stated = status.or_else(|| properties?.provisioning_state);
    Ok(stated.map(|stated| (PollerStatus::from(stated.as_str()), format!("it ended as {stated}: {error}"))))
}

#[must_use]
pub const fn is_pending(status: &PollerStatus) -> bool { matches!(status, PollerStatus::InProgress | PollerStatus::UnknownValue(_)) }
