use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::app::source::Source;
use zirbana::telemetry::Telemetry;
use zirbana_deployment::observation::instrumentation;
use zirbana_telemetry::ServiceIdentity;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::separators_are_percent_encoded(
    "review, blue=25%",
    Value::Null,
    ("OTEL_RESOURCE_ATTRIBUTES", "service.namespace=studio,service.name=portfolio,deployment.environment.name=review%2C%20blue%3D25%25,zirbana.application=portfolio.web")
)]
#[case::a_signal_keeps_its_own_endpoint(
    "production",
    json!({ "endpoint": "https://collector.example.net/otlp", "metrics": { "endpoint": "https://prometheus.example.net/api/v1/otlp/v1/metrics" } }),
    ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "https://prometheus.example.net/api/v1/otlp/v1/metrics")
)]
#[case::every_attribute_of_the_service_stays("production", Value::Null, ("OTEL_NODE_RESOURCE_DETECTORS", "host,os,process,env"))]
fn an_app_describes_itself_to_its_collector(#[case] environment: &str, #[case] telemetry: Value, #[case] (name, value): (&str, &str)) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let source = serde_path_to_error::deserialize::<_, Source>(json!({ "node": { "path": "./apps/portfolio" } }))?;
    let settings = serde_path_to_error::deserialize::<_, Option<Telemetry>>(telemetry)?;
    let variables = instrumentation(&ServiceIdentity::new("studio", environment, "portfolio"), Some("portfolio.web"), settings.as_ref(), &source);
    assert_eq!(variables.into_iter().collect::<BTreeMap<_, _>>().get(name).map(String::as_str), Some(value), "{name}");
    Ok(())
}
