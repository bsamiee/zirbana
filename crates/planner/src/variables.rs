use core::iter;

use zirbana_document::{App, Base, Kind, Name, Source, reserved};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn local_telemetry(backend: &Name, app: &App, process: u32) -> Vec<(&'static str, String)> {
    let based = match &app.source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true")),
        Source::Base(Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => None,
    };
    let local = const { reserved(Kind::Environment).unwrap() };
    let attributes = format!("service.namespace={backend},deployment.environment.name={local},service.instance.id={}.{process}", app.id.name());
    let fixed = [
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
        ("OTEL_LOGS_EXPORTER", "none"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "32768"),
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "64"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "16"),
        ("OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT", "16"),
    ];
    let fixed = iter::chain(fixed, based).map(|(name, value)| (name, value.to_owned()));
    fixed.chain([("OTEL_SERVICE_NAME", app.id.name().to_string()), ("OTEL_RESOURCE_ATTRIBUTES", attributes)]).collect()
}
