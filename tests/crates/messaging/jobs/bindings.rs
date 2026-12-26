use core::{error::Error, future::pending};
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use schemars::schema_for;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use zirbana_jobs::bindings::{Request, Response, WorkerOptions, protocol, serve};

use crate::decode;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Deserialize)]
struct Exchange {
    opening: Map<String, Value>,
    failure: Value,
    outcomes: Map<String, Value>,
    served: Vec<Scenario>,
    faulted: Vec<Scenario>,
    asked: Vec<Scenario>,
    transactions: BTreeMap<String, Scenario>,
    external: BTreeMap<String, Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
struct Turn {
    engine: Vec<Value>,
    worker: Vec<Value>,
}

impl Exchange {
    fn expand(&self, value: &Value) -> Value {
        match value {
            Value::Object(fields) if fields.contains_key("failure") => self.failure.clone(),
            Value::Object(fields) => fields
                .iter()
                .map(|(name, field)| {
                    let expanded = match (name.as_str(), field) {
                        ("id" | "delivery", Value::String(short)) => Value::String(format!("{short:0>32}")),
                        ("outcome", Value::String(outcome)) => self.outcomes.get(outcome).map_or(Value::Null, |result| self.expand(result)),
                        ("payload" | "result" | "headers", _) => field.clone(),
                        _ => self.expand(field),
                    };
                    (name.clone(), expanded)
                })
                .collect(),
            _ => value.clone(),
        }
    }

    fn messages(&self, side: impl Fn(&Turn) -> &[Value]) -> Vec<Value> {
        let scenarios = self.served.iter().chain(&self.faulted).chain(&self.asked).chain(self.transactions.values()).chain(self.external.values());
        let lines = scenarios.flat_map(|scenario| &scenario.turns).flat_map(side).filter(|line| !line.is_null()).map(|line| self.expand(line));
        lines.map(|line| if line.get("outcome").is_some() { json!({ "complete": line }) } else { line }).collect()
    }
}

fn schema_paths(schema: &Value, root: &Value, path: &str) -> BTreeSet<String> {
    let schema = schema.get("$ref").and_then(Value::as_str).and_then(|reference| root.pointer(reference.trim_start_matches('#'))).unwrap_or(schema);
    let cases = ["oneOf", "anyOf"].into_iter().filter_map(|key| schema.get(key)?.as_array()).flatten().filter(|case| case.get("type").is_none_or(|kind| kind != "null"));
    let fields = schema.get("properties").and_then(Value::as_object).into_iter().flatten().flat_map(|(name, field)| schema_paths(field, root, &format!("{path}/{name}")));
    let words = schema.get("enum").and_then(Value::as_array).into_iter().flatten().chain(schema.get("const")).filter_map(Value::as_str).map(|word| format!("{path}/{word}"));
    let found = cases.flat_map(|case| schema_paths(case, root, path)).chain(fields).chain(words).collect::<BTreeSet<_>>();
    if found.is_empty() { BTreeSet::from([format!("{path}/*")]) } else { found }
}

fn message_paths(line: &Value, path: &str) -> BTreeSet<String> {
    match line {
        Value::Object(fields) if !fields.is_empty() => fields.iter().flat_map(|(name, field)| message_paths(field, &format!("{path}/{name}"))).collect(),
        Value::String(word) => BTreeSet::from([format!("{path}/{word}")]),
        _ => BTreeSet::from([format!("{path}/")]),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WORKER_OPTIONS]

#[rstest]
#[case::unknown_backoff(r#""worker":{"retry":{"backoff":"8s"}}"#, "worker.retry.backoff")]
#[case::without_attempts(r#""worker":{"retry":{"attempts":0}}"#, "worker.retry.attempts")]
#[case::without_slots(r#""slots":0"#, "slots")]
#[case::without_time(r#""worker":{"timeout":"0s"}"#, "worker.timeout")]
#[case::of_no_fixed_length(r#""worker":{"timeout":"1mo"}"#, "worker.timeout")]
#[case::beyond_a_calendar(r#""worker":{"timeout":"366001d"}"#, "worker.timeout")]
#[case::on_no_schedule(r#""worker":{"schedules":[{"cron":"0,,5 3 * * *"}]}"#, "worker.schedules[0].cron")]
fn invalid_worker_options_report_the_field_path(#[case] setting: &str, #[case] field: &str) {
    let refused = decode::<WorkerOptions>(&format!(r#"{{"protocol":"any","source":{{"url":"postgres://db/media","name":"uploads"}},{setting}}}"#));
    assert_eq!(refused.err().map(|error| error.path().to_string()).as_deref(), Some(field), "{setting}");
}

// --- [PROTOCOL]

#[test]
fn sdk_examples_cover_request_and_response_fields() -> Result<(), Box<dyn Error>> {
    let mut exchange = decode::<Exchange>(include_str!("../../../sdks/jobs.json"))?;
    exchange.opening.insert("protocol".to_owned(), json!(protocol()));
    decode::<WorkerOptions>(&serde_json::to_string(&exchange.opening)?)?;
    let requests = exchange.messages(|turn| &turn.worker);
    let responses = exchange.messages(|turn| &turn.engine);
    requests.iter().try_for_each(|line| decode::<Request>(&line.to_string()).map(drop).map_err(|error| format!("{line}: {error}")))?;
    for (messages, schema) in [(requests, schema_for!(Request).to_value()), (responses, schema_for!(Response).to_value())] {
        let declared = schema_paths(&schema, &schema, "");
        let examples = messages.iter().flat_map(|line| message_paths(line, "")).collect::<BTreeSet<_>>();
        let unknown = |path: &&String| !declared.iter().any(|field| field.starts_with(path.as_str()) || field.strip_suffix('*').is_some_and(|prefix| path.starts_with(prefix)));
        let missing = |field: &&String| field.rsplit_once('/').is_none_or(|(parent, _)| !examples.iter().any(|path| path.strip_prefix(parent).is_some_and(|suffix| suffix.starts_with('/'))));
        assert_eq!(examples.iter().filter(unknown).collect::<Vec<_>>(), Vec::<&String>::new(), "unknown protocol paths");
        assert_eq!(declared.iter().filter(missing).collect::<Vec<_>>(), Vec::<&String>::new(), "fields missing from SDK examples");
    }
    Ok(())
}

#[rstest]
#[case::typescript(include_str!("../../../../sdks/typescript/zirbana/protocol.ts"))]
#[case::python(include_str!("../../../../sdks/python/zirbana/python/zirbana/_protocol.py"))]
#[case::dotnet(include_str!("../../../../sdks/dotnet/Zirbana.Engine/Protocol.g.cs"))]
fn generated_sdk_uses_the_engine_protocol(#[case] source: &str) {
    let expected = protocol();
    assert!(source.contains(&expected), "SDK protocol differs from {expected}, run cargo xtask generate");
}

#[rstest]
#[case::missing_protocol(json!({ "source": { "url": "postgres://db.invalid/media", "name": "uploads" } }), "none")]
#[case::different_protocol(json!({ "protocol": "0f0f0f0f", "queue": "uploads" }), "0f0f0f0f")]
#[tokio::test]
async fn protocol_mismatch_reports_both_versions_before_connecting(#[case] opening: Value, #[case] client: &str) -> Result<(), Box<dyn Error>> {
    let mut written = Vec::new();
    let reason = serve(format!("{opening}\n").as_bytes(), &mut written, pending()).await.err().ok_or("worker accepted an incompatible client")?.to_string();
    let engine = std::env::current_exe()?.display().to_string();
    assert!([client, &protocol(), &engine].iter().all(|part| reason.contains(*part)), "{reason}");
    assert_eq!(written, Vec::<u8>::new(), "lines before the refusal");
    Ok(())
}
