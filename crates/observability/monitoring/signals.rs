use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::AnyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{
    DEPLOYMENT_ENVIRONMENT_NAME, ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, NETWORK_PEER_ADDRESS, SERVICE_NAME, SERVICE_NAMESPACE, URL_FULL,
};
use reqwest::Response;
use zirbana_telemetry::Batch;
use zirbana_telemetry::signals::{resource_logs, text, timestamp, unix_nanos};

use crate::probes::{Check, CheckResult};

const EVENT: &str = "probe.http";
const LOCATION: &str = "probe.location";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Check<'_> {
    #[must_use]
    pub fn to_batch(&self) -> Batch {
        let (severity, text) = match self.failure {
            None => (SeverityNumber::Info, "INFO"),
            Some(_) => (SeverityNumber::Error, "ERROR"),
        };
        let response = self.response.as_ref().ok();
        let attributes = [
            KeyValue::new(HTTP_REQUEST_METHOD, self.method.to_string()),
            KeyValue::new(URL_FULL, self.endpoint.clone()),
            KeyValue::new(LOCATION, self.probe.location.to_owned()),
            KeyValue::new("probe.duration", self.elapsed.as_secs_f64()),
        ]
        .into_iter()
        .chain(response.map(|response| KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(response.status().as_u16()))))
        .chain(response.and_then(Response::remote_addr).map(|peer| KeyValue::new(NETWORK_PEER_ADDRESS, peer.ip().to_string())))
        .chain(self.failure.clone().map(|failure| KeyValue::new(ERROR_TYPE, failure)));
        let record = LogRecord {
            time_unix_nano: unix_nanos(self.started),
            observed_time_unix_nano: unix_nanos(self.observed),
            severity_number: severity.into(),
            severity_text: text.to_owned(),
            body: Some(AnyValue { value: Some(Value::StringValue(self.to_string())) }),
            attributes: Attributes::from(attributes).0,
            event_name: EVENT.to_owned(),
            ..LogRecord::default()
        };
        let identity = [(SERVICE_NAMESPACE, self.probe.namespace), (DEPLOYMENT_ENVIRONMENT_NAME, self.probe.environment), (SERVICE_NAME, self.probe.name)];
        let identity = identity.map(|(key, value)| KeyValue::new(key, value.to_owned()));
        Batch::Logs(ExportLogsServiceRequest { resource_logs: vec![resource_logs(identity, vec![record])] })
    }
}

impl CheckResult {
    #[must_use]
    pub fn from_log(record: &LogRecord, location: &str) -> Option<Self> {
        let value = |attribute| text(&record.attributes, attribute);
        match record.event_name.as_str() {
            EVENT if value(LOCATION) == Some(location) => Some(Self { started: timestamp(record.time_unix_nano)?, failure: value(ERROR_TYPE).map(str::to_owned) }),
            _ => None,
        }
    }
}
