use core::time::Duration;
use std::collections::BTreeMap;

use http::{HeaderMap, HeaderName, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use zirbana::names::{Endpoint, Name, VariableName};
use zirbana::route::Email;
use zirbana::telemetry::{AlertReceiver, AlertTransport, Severity};
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::storage::{DeliveryError, Destination, Receiver};

use super::Settings;
use crate::accounts::Secrets;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReceiverSettings {
    name: Name,
    minimum: Severity,
    transport: Transport,
    timeout: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Transport {
    Webhook { endpoint: Endpoint, headers: BTreeMap<String, Secret> },
    Slack(Secret),
    PagerDuty { endpoint: Option<Endpoint>, routing_key: Secret },
    Mail { relay: Secret, from: Email, to: Email },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
struct Secret(#[serde(serialize_with = "write_secret")] SecretString);

impl ReceiverSettings {
    pub(crate) fn resolve(stated: &AlertReceiver, secrets: &Secrets, timeout: Duration) -> Result<Self, DeploymentError> {
        let secret = |variable: &VariableName| {
            secrets.names.get(variable.as_ref()).cloned().ok_or_else(|| DeploymentError::Destination { name: stated.name.to_string(), reason: format!("requires secret `{variable}`") })
        };
        let transport = match &stated.transport {
            AlertTransport::Webhook { endpoint, headers } => {
                let headers = headers.iter().flatten().map(|(header, variable)| Ok((header.to_string(), Secret(secret(variable)?)))).collect::<Result<_, DeploymentError>>()?;
                Transport::Webhook { endpoint: endpoint.clone(), headers }
            }
            AlertTransport::Slack { url } => Transport::Slack(Secret(secret(url)?)),
            AlertTransport::PagerDuty { routing_key, endpoint } => Transport::PagerDuty { endpoint: endpoint.clone(), routing_key: Secret(secret(routing_key)?) },
            AlertTransport::Mail { relay, from, to } => Transport::Mail { relay: Secret(secret(relay)?), from: from.clone(), to: to.clone() },
        };
        Ok(Self { name: stated.name.clone(), minimum: stated.minimum, transport, timeout: stated.timeout.map_or(timeout, Into::into) })
    }

    pub(crate) fn destination(&self) -> Result<Destination<'_>, DeploymentError> {
        let receiver = self.receiver().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during(format!("configure alert receiver {}", self.name)))?;
        Ok(Destination { name: self.name.as_ref(), receiver, minimum: self.minimum, .. })
    }

    fn receiver(&self) -> Result<Receiver, DeliveryError> {
        match &self.transport {
            Transport::Webhook { endpoint, headers } => {
                let headers = headers
                    .iter()
                    .map(|(name, secret)| {
                        let invalid = || InvalidSetting { setting: "webhook header", reason: format!("`{name}` requires an HTTP header name and value") };
                        let (name, mut value) = (HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?, HeaderValue::from_str(secret.0.expose_secret()).map_err(|_| invalid())?);
                        value.set_sensitive(true);
                        Ok((name, value))
                    })
                    .collect::<Result<HeaderMap, InvalidSetting>>()?;
                Receiver::webhook(endpoint.as_ref().clone(), headers, self.timeout)
            }
            Transport::Slack(url) => {
                let endpoint = url.0.expose_secret().parse().map_err(|_| InvalidSetting { setting: "Slack webhook", reason: "requires an HTTP or HTTPS URL".to_owned() })?;
                Receiver::slack(endpoint, self.timeout)
            }
            Transport::PagerDuty { endpoint, routing_key } => Receiver::pagerduty(endpoint.as_ref().map(|endpoint| endpoint.as_ref().clone()), routing_key.0.clone(), self.timeout),
            Transport::Mail { relay, from, to } => Receiver::mail(&relay.0, from.as_ref(), to.as_ref(), self.timeout),
        }
    }
}

impl Settings {
    pub(super) fn destinations(&self) -> Vec<Destination<'_>> {
        self.receivers.iter().filter_map(|held| held.destination().inspect_err(|error| tracing::warn!(%error, "alert receiver unavailable")).ok()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn write_secret<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
