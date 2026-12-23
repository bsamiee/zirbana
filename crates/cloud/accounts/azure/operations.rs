use core::fmt;

use azure_core::http::headers::HeaderName;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, RawResponse, Request, StatusCode, Url};
use serde::{Deserialize, Serialize};

use super::{Client, same_origin};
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
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let locator = match self {
            Self::Status(url) | Self::Location(url) | Self::Resource(url) => url,
        };
        f.write_str(locator)
    }
}

#[derive(Deserialize)]
struct OperationMonitor {
    status: Option<PollerStatus>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ResourceMonitor {
    properties: Option<Provisioning>,
    error: Option<serde_json::Value>,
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
        let location = header("location");
        let monitor = status
            .or(location)
            .map(|link| {
                let mut url = request.join(link).map_err(ProviderError::sdk(Provider::Azure, "address the Azure operation"))?;
                same_origin(&url, request).then_some(()).ok_or_else(|| ProviderError::sdk(Provider::Azure, "address the Azure operation")("the monitor changed the Resource Manager origin"))?;
                let version = request.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then_some(version));
                if let Some(version) = version.filter(|_| !url.query_pairs().any(|(name, _)| name.eq_ignore_ascii_case("api-version"))) {
                    url.query_pairs_mut().append_pair("api-version", &version);
                }
                Ok(match status {
                    Some(_) => Self::Status(url.to_string()),
                    None => Self::Location(url.to_string()),
                })
            })
            .transpose()?;
        match monitor {
            Some(operation) => Ok(Some(operation)),
            None => {
                let body = response.body().as_ref();
                let outcome = (!body.is_empty()).then(|| parse::<ResourceMonitor>(body).ok()).flatten();
                match outcome.and_then(|monitor_body| monitor_body.properties.and_then(|properties| properties.provisioning_state).map(|state| (state, monitor_body.error))) {
                    Some((terminal @ (PollerStatus::Failed | PollerStatus::Canceled), error)) =>
                        Err(ProviderError::sdk(Provider::Azure, "complete the Azure operation")(format!("{request}: {} {}", status_label(&terminal), error.unwrap_or(serde_json::Value::Null)))),
                    Some((progress, _)) if is_pending(&progress) => Ok(Some(Self::Resource(request.to_string()))),
                    _ => Ok((response.status() == StatusCode::Accepted).then(|| Self::Resource(request.to_string()))),
                }
            }
        }
    }

    pub async fn is_finished(&self, client: &Client) -> Result<bool, ProviderError> {
        let location = match self {
            Self::Status(url) | Self::Location(url) | Self::Resource(url) => url,
        };
        let url = Url::parse(location).map_err(ProviderError::sdk(Provider::Azure, "address the Azure operation"))?;
        let response = client.send(Request::new(url, Method::Get)).await.map_err(ProviderError::sdk(Provider::Azure, "read the Azure operation"))?;
        let body = response.body().as_ref();
        let (status, error) = match self {
            Self::Status(_) | Self::Location(_) if response.status() == StatusCode::NoContent => return Ok(true),
            Self::Status(_) => (!body.is_empty())
                .then(|| parse::<OperationMonitor>(body))
                .transpose()
                .map_err(ProviderError::sdk(Provider::Azure, "read the Azure operation status"))?
                .map_or((None, None), |monitor| (monitor.status, monitor.error)),
            Self::Location(_) | Self::Resource(_) => (!body.is_empty())
                .then(|| parse::<ResourceMonitor>(body))
                .transpose()
                .map_err(ProviderError::sdk(Provider::Azure, "read the Azure operation status"))?
                .map_or((None, None), |monitor| (monitor.properties.and_then(|properties| properties.provisioning_state), monitor.error)),
        };
        match status.as_ref() {
            Some(PollerStatus::Succeeded) => Ok(true),
            Some(terminal @ (PollerStatus::Failed | PollerStatus::Canceled)) =>
                Err(ProviderError::sdk(Provider::Azure, "complete the Azure operation")(format!("{location}: {} {}", status_label(terminal), error.unwrap_or(serde_json::Value::Null)))),
            Some(progress) if is_pending(progress) => Ok(false),
            None if response.status() == StatusCode::Accepted => Ok(false),
            None if matches!(self, Self::Location(_)) => Ok(true),
            other => Err(ProviderError::sdk(Provider::Azure, "identify the Azure operation status")(format!("{location} returned status {}", other.map_or("None", status_label)))),
        }
    }

    #[must_use]
    pub fn is_within(&self, subscription: &str, resource_group: Option<&str>) -> bool {
        let (Self::Status(url) | Self::Location(url) | Self::Resource(url)) = self;
        Url::parse(url).is_ok_and(|url| {
            url.path_segments().is_some_and(|mut segments| {
                matches!((segments.next(), segments.next()), (Some(kind), Some(actual)) if kind.eq_ignore_ascii_case("subscriptions") && actual.eq_ignore_ascii_case(subscription))
                    && match (segments.next(), segments.next(), resource_group) {
                        (Some(kind), Some(actual), Some(expected)) if kind.eq_ignore_ascii_case("resourceGroups") => actual.eq_ignore_ascii_case(expected),
                        _ => true,
                    }
            })
        })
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
