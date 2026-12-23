use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::AnyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::SCHEMA_URL;
use opentelemetry_semantic_conventions::attribute::{
    DEPLOYMENT_ENVIRONMENT_NAME, ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, NETWORK_PEER_ADDRESS, SERVICE_NAME, SERVICE_NAMESPACE, URL_FULL,
};
use reqwest::Response;
use zirbana_telemetry::Batch;
use zirbana_telemetry::resources::instrumentation_scope;
use zirbana_telemetry::signals::unix_nanos;

use crate::probes::Check;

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
            KeyValue::new("probe.location", self.probe.location.to_owned()),
            KeyValue::new("probe.duration", self.elapsed.as_secs_f64()),
        ]
        .into_iter()
        .chain(response.map(|response| KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(response.status().as_u16()))))
        .chain(response.and_then(Response::remote_addr).map(|peer| KeyValue::new(NETWORK_PEER_ADDRESS, peer.ip().to_string())))
        .chain(self.failure.clone().map(|failure| KeyValue::new(ERROR_TYPE, failure)));
        let record = LogRecord {
            time_unix_nano: unix_nanos(self.started).unwrap_or_default(),
            observed_time_unix_nano: unix_nanos(self.observed).unwrap_or_default(),
            severity_number: severity.into(),
            severity_text: text.to_owned(),
            body: Some(AnyValue { value: Some(Value::StringValue(self.to_string())) }),
            attributes: Attributes::from(attributes).0,
            event_name: "probe.http".to_owned(),
            ..LogRecord::default()
        };
        let identity = [(SERVICE_NAMESPACE, self.probe.namespace), (DEPLOYMENT_ENVIRONMENT_NAME, self.probe.environment), (SERVICE_NAME, self.probe.name)];
        let resource = Attributes::from(identity.map(|(key, value)| KeyValue::new(key, value.to_owned()))).0;
        Batch::Logs(ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource { attributes: resource, ..Resource::default() }),
                scope_logs: vec![ScopeLogs { scope: Some(instrumentation_scope()), log_records: vec![record], schema_url: SCHEMA_URL.to_owned() }],
                schema_url: SCHEMA_URL.to_owned(),
            }],
        })
    }
}
