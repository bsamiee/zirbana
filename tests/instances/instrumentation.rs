use std::collections::BTreeMap;

use itertools::Itertools;
use rstest::rstest;
use uuid::Uuid;
use zirbana_deployment::observation::{Instrumentation, release_attributes};
use zirbana_project_tests::decode;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::node(r#"{"node":{"path":"./apps/portfolio"}}"#, Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")))]
#[case::python(r#"{"python":{"path":"./apps/portfolio"}}"#, Some(("OTEL_PYTHON_LOG_CORRELATION", "true")))]
#[case::rust(r#"{"rust":{"path":"./apps/portfolio"}}"#, None)]
fn telemetry_preserves_runtime_configuration_and_release_identity(#[case] source: &str, #[case] runtime: Option<(&str, &str)>) -> Result<(), Box<dyn core::error::Error>> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","telemetry":{{
            "endpoint":"https://collector.example.net/otlp","protocol":"grpc",
            "metrics":{{"endpoint":"https://prometheus.example.net/api/v1/otlp/v1/metrics","protocol":"http/protobuf"}},
            "logs":{{"endpoint":"https://logs.example.net:4317"}}
        }},"apps":[{{"id":"app:portfolio","source":{source}}}]}}"#
    ))?;
    let app = document.apps.first().ok_or("the fixture requires an app")?;
    let instrumentation = Instrumentation { namespace: document.backend.as_ref(), environment: "local", service: app.id.name().as_ref(), instance: "portfolio.4242", process: None, settings: None };
    let local = instrumentation.variables(&app.source).into_iter().collect::<BTreeMap<_, _>>();
    let expected = [
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
        ("OTEL_SERVICE_NAME", "portfolio"),
        ("OTEL_RESOURCE_ATTRIBUTES", "service.namespace=studio,deployment.environment.name=local,service.instance.id=portfolio.4242"),
    ]
    .into_iter()
    .chain(runtime)
    .map(|(key, value)| (key, value.to_owned()))
    .collect::<BTreeMap<_, _>>();
    assert_eq!(local, expected);

    let revision = "a6497525-b98e-4637-9ef6-b6b5c6882ddd";
    let deployment = Instrumentation { environment: "review, blue=25%", process: Some("portfolio.web"), settings: document.telemetry.as_ref(), ..instrumentation };
    let (attributes, variables): (Vec<_>, Vec<_>) = deployment.variables(&app.source).into_iter().partition(|(name, _)| *name == "OTEL_RESOURCE_ATTRIBUTES");
    let released = attributes.iter().map(|(_, value)| release_attributes(value, Uuid::parse_str(revision).unwrap_or_default())).collect::<Vec<_>>();
    let expected_variables = [
        ("OTEL_SERVICE_NAME", "portfolio"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example.net/otlp"),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "https://prometheus.example.net/api/v1/otlp/v1/metrics"),
        ("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL", "http/protobuf"),
        ("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "https://logs.example.net:4317/"),
    ]
    .into_iter()
    .chain(runtime)
    .counts();
    assert_eq!(variables.iter().map(|(name, value)| (*name, value.as_str())).counts(), expected_variables);
    assert_eq!(
        released.iter().flat_map(|value| value.split(',')).counts(),
        [
            "service.namespace=studio",
            "deployment.environment.name=review%2C%20blue%3D25%25",
            "service.instance.id=portfolio.4242",
            "zirbana.application=portfolio.web",
            &format!("service.version={revision}"),
            &format!("deployment.id={revision}"),
        ]
        .into_iter()
        .counts()
    );
    Ok(())
}
