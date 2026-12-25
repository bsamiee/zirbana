use jiff::SignedDuration;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_semantic_conventions::attribute::{ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, NETWORK_PEER_ADDRESS, TLS_SERVER_NOT_AFTER, URL_FULL};
use zirbana_telemetry::signals::{log_record, resource_logs, unix_nanos};
use zirbana_telemetry::{Batch, ServiceIdentity};

use crate::probes::{Answer, Check};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Check<'_> {
    #[must_use]
    pub fn to_batch(&self) -> Batch {
        let Self { probe, endpoint, started, elapsed, answer: Answer { method, status, peer, certificate_expires, failure } } = self;
        let severity = if failure.is_none() { SeverityNumber::Info } else { SeverityNumber::Error };
        let attributes = [
            Some(KeyValue::new(URL_FULL, endpoint.clone())),
            Some(KeyValue::new("probe.location", probe.location.to_owned())),
            Some(KeyValue::new("probe.duration", elapsed.as_secs_f64())),
            method.clone().map(|method| KeyValue::new(HTTP_REQUEST_METHOD, method)),
            status.map(|status| KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(status))),
            peer.map(|peer| KeyValue::new(NETWORK_PEER_ADDRESS, peer.to_string())),
            certificate_expires.map(|expires| KeyValue::new(TLS_SERVER_NOT_AFTER, expires.to_string())),
            failure.as_ref().map(|failure| KeyValue::new(ERROR_TYPE, failure.kind.clone())),
        ];
        let completed = started.saturating_add(SignedDuration::try_from(*elapsed).unwrap_or(SignedDuration::MAX)).unwrap_or(*started);
        let record = LogRecord { observed_time_unix_nano: unix_nanos(completed), ..log_record(*started, severity, "probe", self.to_string(), attributes.into_iter().flatten()) };
        let service = ServiceIdentity::new(probe.namespace, probe.environment, probe.name);
        Batch::Logs(ExportLogsServiceRequest { resource_logs: vec![resource_logs(service.attributes(), vec![record])] })
    }
}
