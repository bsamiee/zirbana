use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use serde_with::DisplayFromStr;
use url::Position;
use zirbana_monitoring::alerts::Rule;
pub use zirbana_monitoring::alerts::Severity;
use zirbana_monitoring::thresholds::Threshold;
use zirbana_telemetry::Protocol;

use crate::names::{Endpoint, HeaderName, Name, VariableName};
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind};
use crate::route::Email;
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Continuous collection on the machines of an environment.", transform = builder(&[]))]
pub struct Collection {
    #[schemars(description = "Time between samples on each machine.")]
    pub every: Duration = Duration::from_secs(const { NonZero::new(60).unwrap() }),
    #[schemars(description = "Receiver and query store on a machine of the environment. Omit when an external telemetry receiver stores the team's history.")]
    pub store: Option<ObservationStore> = None,
    #[schemars(description = "Retention for observations on each collecting machine and at the team's store.")]
    pub retention: SignalRetention = SignalRetention { .. },
}

#[record]
#[schemars(description = "An OTLP receiver and observation history that the team can query.", transform = builder(&["on", "listen", "endpoint"]))]
pub struct ObservationStore {
    #[schemars(description = "Machine that serves the shared observation history.")]
    pub on: Id<{ Kind::Machine }>,
    #[schemars(description = "IP address and port the receiver listens on, such as `10.20.0.4:4318` or `[::]:4318`.")]
    pub listen: SocketAddr,
    #[schemars(description = "Receiver base URL reachable from the collecting machines, app containers and team clients.")]
    pub endpoint: Endpoint,
}

#[record(Default)]
pub struct SignalRetention {
    pub metrics: SignalLimit = SignalLimit { .. },
    pub logs: SignalLimit = SignalLimit { .. },
    pub traces: SignalLimit = SignalLimit { .. },
}

impl SignalRetention {
    #[must_use]
    pub fn deletes_beyond(&self, held: &Self) -> bool {
        [(held.metrics, self.metrics), (held.logs, self.logs), (held.traces, self.traces)]
            .into_iter()
            .any(|(held, stated)| stated.age < held.age || stated.size.is_some_and(|size| held.size.is_none_or(|previous| size < previous)) || stated.backlog < held.backlog)
    }
}

#[record(Default, Copy)]
pub struct SignalLimit {
    #[schemars(description = "Maximum age from receipt.")]
    pub age: Duration = Duration::from_secs(const { NonZero::new(7 * 24 * 60 * 60).unwrap() }),
    #[schemars(description = "Maximum total compressed payload bytes. Omit to limit by age alone.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Maximum compressed bytes awaiting export per destination. Oldest deliveries drop first.")]
    pub backlog: Size = Size(const { NonZero::new(256 << 20).unwrap() }),
}

#[record]
#[schemars(description = "OpenTelemetry collector that receives the metrics, logs and traces of every app.", transform = builder(&["endpoint"]))]
pub struct Telemetry {
    #[schemars(description = "Collector base URL. HTTP exporters append the path for each signal.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Export transport. Defaults to OTLP over HTTP with binary protobuf.")]
    pub protocol: Option<Protocol> = None,
    #[schemars(description = "Destination of metrics. Defaults to the collector.")]
    pub metrics: Option<Exporter> = None,
    #[schemars(description = "Destination of logs. Defaults to the collector.")]
    pub logs: Option<Exporter> = None,
    #[schemars(description = "Destination of traces. Defaults to the collector.")]
    pub traces: Option<Exporter> = None,
    #[schemars(description = "Request headers the collector asks for, such as an API key, each with the name of the secret that holds its value. No plan, state or log shows the value.")]
    pub headers: BTreeMap<HeaderName, VariableName> = BTreeMap::new(),
    #[schemars(description = "Maximum export request size. Defaults to 64 MiB.")]
    pub request: Option<Size> = None,
    #[schemars(description = "Maximum collector response size. Defaults to 4 MiB.")]
    pub response: Option<Size> = None,
}

#[record]
#[schemars(rename = "Otlp", description = "OTLP endpoint that receives one signal in place of the collector.", transform = builder(&["endpoint"]))]
pub struct Exporter {
    #[schemars(description = "Exact endpoint for this signal, including its complete path for OTLP over HTTP.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Transport for this signal. Inherits the collector protocol when omitted.")]
    pub protocol: Option<Protocol> = None,
}

#[record]
#[schemars(description = "An application or service endpoint that publishes Prometheus metrics in this environment.", transform = builder(&["endpoint", "service"]))]
pub struct Scrape {
    #[schemars(description = "Exact HTTP or HTTPS metrics endpoint, including its path.")]
    pub endpoint: Endpoint,
    #[schemars(description = "Service name in the captured metrics, and any name for a service outside this environment. Use an app's own name to read its metrics beside its containers.")]
    pub service: Name,
    #[schemars(description = "Stable name for this endpoint within the service. Defaults to its host, port and path.")]
    pub instance: Option<Name> = None,
    #[schemars(description = "Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Maximum response size to ingest from this endpoint. Defaults to 16 MiB.")]
    pub maximum: Option<Size> = None,
}

impl Scrape {
    #[must_use]
    pub fn target(&self) -> &str { self.instance.as_ref().map_or_else(|| &self.endpoint.as_ref()[Position::BeforeHost..Position::AfterPath], AsRef::as_ref) }

    #[must_use]
    pub fn identity(&self) -> String { format!("{}/{}", self.service, self.target()) }
}

#[record]
#[schemars(description = "Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.", transform = builder(&["rule", "metric"]))]
pub struct Alert {
    #[serde_as(as = "DisplayFromStr")]
    #[schemars(
        with = "String",
        description = "Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules.",
        extend("examples" = ["disk=above:0.9:10m:3m"])
    )]
    pub rule: Rule<Threshold>,
    #[schemars(description = "Name of the metric whose series the rule judges.")]
    pub metric: String,
    #[schemars(description = "Service whose series the rule judges. Defaults to every service of the environment.")]
    pub service: Option<Name> = None,
    #[schemars(description = "Judge the growth of a counter per second in place of its value.")]
    pub rate: bool = false,
    #[schemars(description = "Severity for receiver routing. Defaults to warning.")]
    pub severity: Severity = Severity::Warning,
}

#[record]
#[schemars(description = "Named destination for firing alerts and their recoveries.", transform = builder(&["name", "transport"]))]
pub struct AlertReceiver {
    pub name: Name,
    pub transport: AlertTransport,
    #[schemars(description = "Lowest severity to send to this receiver. Defaults to info.")]
    #[serde(default = "minimum_severity")]
    pub minimum: Severity,
    #[schemars(description = "Time allowed for one delivery attempt. Defaults to the monitoring timeout.")]
    pub timeout: Option<Duration> = None,
}

#[record]
#[schemars(description = "Transport used to send alert notifications.")]
pub enum AlertTransport {
    #[serde(rename = "alertWebhook")]
    #[schemars(description = "POST a JSON notification to an HTTP or HTTPS receiver.", transform = builder(&["endpoint"]))]
    Webhook {
        endpoint: Endpoint,
        #[schemars(description = "Request headers and the variable names that supply their values.")]
        headers: Option<BTreeMap<HeaderName, VariableName>>,
    },
    #[serde(rename = "alertSlack")]
    #[schemars(description = "Post firing and recovery messages through a Slack incoming webhook.", transform = builder(&["url"]))]
    Slack {
        #[schemars(description = "Variable holding the complete Slack incoming webhook URL.")]
        url: VariableName,
    },
    #[serde(rename = "alertPagerDuty")]
    #[schemars(description = "Trigger and resolve through the PagerDuty Events API v2 integration.", transform = builder(&["routingKey"]))]
    PagerDuty {
        #[schemars(description = "Variable holding the Events API v2 integration key.")]
        #[serde(rename = "routingKey")]
        routing_key: VariableName,
        #[schemars(description = "Override the PagerDuty Events API v2 enqueue URL.")]
        endpoint: Option<Endpoint>,
    },
    #[serde(rename = "alertMail")]
    #[schemars(description = "Send a message through an SMTP relay for each firing alert and its recovery.", transform = builder(&["relay", "from", "to"]))]
    Mail {
        #[schemars(description = "Variable holding the SMTP relay URL, including credentials when required.")]
        relay: VariableName,
        from: Email,
        to: Email,
    },
}

impl AlertReceiver {
    pub fn variables(&self) -> impl Iterator<Item = &VariableName> {
        let (variable, headers) = match &self.transport {
            AlertTransport::Webhook { headers, .. } => (None, headers.as_ref()),
            AlertTransport::Slack { url } => (Some(url), None),
            AlertTransport::PagerDuty { routing_key, .. } => (Some(routing_key), None),
            AlertTransport::Mail { relay, .. } => (Some(relay), None),
        };
        variable.into_iter().chain(headers.into_iter().flat_map(BTreeMap::values))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn minimum_severity() -> Severity { Severity::Info }
