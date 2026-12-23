use core::fmt;

use azure_core::http::headers::HeaderName;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, RawResponse, Request, StatusCode, Url};
use serde::{Deserialize, Serialize};

use super::Client;
use crate::errors::ProviderError;
use crate::http::parse;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Operation {
    Status(String),
    Location(String),
    Resource(String),
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.url()) }
}

#[derive(Default, Deserialize)]
struct Monitor {
    status: Option<PollerStatus>,
    properties: Option<Provisioning>,
    error: Option<serde_json::Value>,
}

impl Monitor {
    fn state(&self) -> Option<&PollerStatus> { self.status.as_ref().or_else(|| self.properties.as_ref()?.provisioning_state.as_ref()) }

    fn failed(&self, url: &str, state: &PollerStatus) -> ProviderError {
        ProviderError::sdk(Provider::Azure, "complete the Azure operation")(format!("{url}: {} {}", status_label(state), self.error.as_ref().unwrap_or(&serde_json::Value::Null)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provisioning {
    provisioning_state: Option<PollerStatus>,
}

impl Operation {
    pub fn from_response(request: &Url, response: &RawResponse) -> Result<Option<Self>, ProviderError> {
        let header = |name| response.headers().get_optional_str(&HeaderName::from_static(name)).map(str::trim).filter(|link| !link.is_empty());
        let status = ["azure-asyncoperation", "operation-location"].into_iter().find_map(header);
        if let Some(link) = status.or_else(|| header("location")) {
            let mut url = request.join(link).map_err(ProviderError::sdk(Provider::Azure, "address the Azure operation"))?;
            let version = request.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then_some(version));
            if let Some(version) = version.filter(|_| !url.query_pairs().any(|(name, _)| name.eq_ignore_ascii_case("api-version"))) {
                url.query_pairs_mut().append_pair("api-version", &version);
            }
            return Ok(Some(if status.is_some() { Self::Status(url.into()) } else { Self::Location(url.into()) }));
        }
        let monitor = parse::<Monitor>(response.body().as_ref()).unwrap_or_default();
        match monitor.state() {
            Some(terminal @ (PollerStatus::Failed | PollerStatus::Canceled)) => Err(monitor.failed(request.as_str(), terminal)),
            state => Ok((state.is_some_and(is_pending) || response.status() == StatusCode::Accepted).then(|| Self::Resource(request.to_string()))),
        }
    }

    pub async fn is_finished(&self, client: &Client) -> Result<bool, ProviderError> {
        let location = self.url();
        let url = Url::parse(location).map_err(ProviderError::sdk(Provider::Azure, "address the Azure operation"))?;
        let response = client.send(Request::new(url, Method::Get)).await.map_err(ProviderError::sdk(Provider::Azure, "read the Azure operation"))?;
        let body = response.body().as_ref();
        let monitor = (!body.is_empty()).then(|| parse::<Monitor>(body)).transpose().map_err(ProviderError::sdk(Provider::Azure, "read the Azure operation status"))?.unwrap_or_default();
        match monitor.state() {
            _ if response.status() == StatusCode::NoContent && !matches!(self, Self::Resource(_)) => Ok(true),
            Some(PollerStatus::Succeeded) => Ok(true),
            Some(terminal @ (PollerStatus::Failed | PollerStatus::Canceled)) => Err(monitor.failed(location, terminal)),
            Some(progress) if is_pending(progress) => Ok(false),
            None if response.status() == StatusCode::Accepted => Ok(false),
            None if matches!(self, Self::Location(_)) => Ok(true),
            other => Err(ProviderError::sdk(Provider::Azure, "identify the Azure operation status")(format!("{location} returned status {}", other.map_or("None", status_label)))),
        }
    }

    #[must_use]
    pub fn is_within(&self, subscription: &str, resource_group: Option<&str>) -> bool {
        Url::parse(self.url()).is_ok_and(|url| {
            url.path_segments().is_some_and(|mut segments| {
                matches!((segments.next(), segments.next()), (Some(kind), Some(actual)) if kind.eq_ignore_ascii_case("subscriptions") && actual.eq_ignore_ascii_case(subscription))
                    && match (segments.next(), segments.next(), resource_group) {
                        (Some(kind), Some(actual), Some(expected)) if kind.eq_ignore_ascii_case("resourceGroups") => actual.eq_ignore_ascii_case(expected),
                        _ => true,
                    }
            })
        })
    }

    fn url(&self) -> &str {
        let (Self::Status(url) | Self::Location(url) | Self::Resource(url)) = self;
        url
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn status_label(status: &PollerStatus) -> &str {
    match status {
        PollerStatus::InProgress => "InProgress",
        PollerStatus::Succeeded => "Succeeded",
        PollerStatus::Failed => "Failed",
        PollerStatus::Canceled => "Canceled",
        PollerStatus::UnknownValue(value) => value.as_str(),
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
