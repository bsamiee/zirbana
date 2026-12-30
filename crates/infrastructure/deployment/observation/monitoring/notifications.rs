use core::time::Duration;
use std::collections::BTreeMap;

use http::{HeaderMap, HeaderName, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use zirbana::names::{Email, Endpoint, Name, VariableName};
use zirbana::telemetry::{AlertReceiver, AlertTransport, Severity};
use zirbana_monitoring::InvalidSetting;
use zirbana_monitoring::alerts::Receiver;

use crate::DeploymentError;
use crate::accounts::Secrets;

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
    pub(crate) fn resolve(declared: &AlertReceiver, secrets: &Secrets, timeout: Duration) -> Result<Self, DeploymentError> {
        let secret = |variable: &VariableName| {
            secrets.names.get(variable.as_ref()).cloned().ok_or_else(|| DeploymentError::Destination { name: declared.name.to_string(), reason: format!("requires secret `{variable}`") })
        };
        let transport = match &declared.transport {
            AlertTransport::Webhook { endpoint, headers } => {
                let headers = headers.iter().flatten().map(|(header, variable)| Ok((header.to_string(), Secret(secret(variable)?)))).collect::<Result<_, DeploymentError>>()?;
                Transport::Webhook { endpoint: endpoint.clone(), headers }
            }
            AlertTransport::Slack { url } => Transport::Slack(Secret(secret(url)?)),
            AlertTransport::PagerDuty { routing_key, endpoint } => Transport::PagerDuty { endpoint: endpoint.clone(), routing_key: Secret(secret(routing_key)?) },
            AlertTransport::Mail { relay, from, to } => Transport::Mail { relay: Secret(secret(relay)?), from: from.clone(), to: to.clone() },
        };
        Ok(Self { name: declared.name.clone(), minimum: declared.minimum, transport, timeout: declared.timeout.map_or(timeout, Into::into) })
    }

    pub(crate) fn receiver(&self) -> Result<Receiver, DeploymentError> {
        let receiver = self.configured().map_err(|source| DeploymentError::from(source).during(format!("configure alert receiver {}", self.name)))?;
        Ok(receiver.with_minimum(self.minimum))
    }

    fn configured(&self) -> Result<Receiver, InvalidSetting> {
        let name = self.name.as_ref();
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
                Receiver::webhook(name, endpoint.as_ref().clone(), headers, self.timeout)
            }
            Transport::Slack(url) => {
                let endpoint = url.0.expose_secret().parse().map_err(|_| InvalidSetting { setting: "Slack webhook", reason: "requires an HTTP or HTTPS URL".to_owned() })?;
                Receiver::slack(name, endpoint, self.timeout)
            }
            Transport::PagerDuty { endpoint, routing_key } => Receiver::pagerduty(name, endpoint.as_ref().map(|endpoint| endpoint.as_ref().clone()), routing_key.0.clone(), self.timeout),
            Transport::Mail { relay, from, to } => Receiver::mail(name, &relay.0, from.as_ref(), to.as_ref(), self.timeout),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn write_secret<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(secret.expose_secret()) }
