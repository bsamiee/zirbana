use std::collections::BTreeMap;

use zirbana_telemetry::Protocol;

use crate::names::{Endpoint, HeaderName, Name, Threshold, VariableName};
use crate::quantities::{Duration, Size};
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[schemars(description = "Time allowed for one scrape before recording the endpoint as unavailable. Defaults to the backend's `timeout`, then to one minute.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Maximum response size to ingest from this endpoint. Defaults to 16 MiB.")]
    pub maximum: Option<Size> = None,
}

#[record]
#[schemars(description = "Limit on a stored metric of this environment, which `telemetry alert` judges for each series of the metric.", transform = builder(&["rule", "metric"]))]
pub struct Alert {
    #[schemars(description = "Rule as name=above:limit:held:fresh-for, name=below:limit:held:fresh-for or name=absent:held. The name tells its alerts from those of the other rules.")]
    pub rule: Threshold,
    #[schemars(description = "Name of the metric whose series the rule judges.")]
    pub metric: String,
    #[schemars(description = "Service whose series the rule judges. Defaults to every service of the environment.")]
    pub service: Option<Name> = None,
    #[schemars(description = "Judge the growth of a counter per second in place of its value.")]
    pub rate: bool = false,
}
