use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::app::source::Source;
use zirbana::telemetry::Telemetry;
use zirbana_deployment::observation::Instrumentation;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::separators_are_percent_encoded(
    "review, blue=25%",
    Value::Null,
    ("OTEL_RESOURCE_ATTRIBUTES", "service.namespace=studio,deployment.environment.name=review%2C%20blue%3D25%25,service.instance.id=portfolio.4242")
)]
#[case::a_signal_keeps_its_own_endpoint(
    "production",
    json!({ "endpoint": "https://collector.example.net/otlp", "metrics": { "endpoint": "https://prometheus.example.net/api/v1/otlp/v1/metrics" } }),
    ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "https://prometheus.example.net/api/v1/otlp/v1/metrics")
)]
#[case::a_local_run_has_no_revision(
    "local",
    Value::Null,
    ("OTEL_RESOURCE_ATTRIBUTES", "service.namespace=studio,deployment.environment.name=local,service.instance.id=portfolio.4242")
)]
fn an_app_describes_itself_to_its_collector(#[case] environment: &str, #[case] telemetry: Value, #[case] (name, value): (&str, &str)) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let source = serde_path_to_error::deserialize::<_, Source>(json!({ "rust": { "path": "./apps/portfolio" } }))?;
    let settings = serde_path_to_error::deserialize::<_, Option<Telemetry>>(telemetry)?;
    let variables = Instrumentation { namespace: "studio", environment, service: "portfolio", instance: "portfolio.4242", process: None, settings: settings.as_ref() }.variables(&source);
    assert_eq!(variables.into_iter().collect::<BTreeMap<_, _>>().get(name).map(String::as_str), Some(value), "{name}");
    Ok(())
}
