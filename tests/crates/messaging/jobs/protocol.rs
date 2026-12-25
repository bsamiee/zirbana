use core::error::Error;
use core::future::pending;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use schemars::schema_for;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncWriteExt, duplex};
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};
use zirbana_jobs::bindings::{Request, Response, WorkerOptions, protocol, serve};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Deserialize)]
struct Script {
    opening: Map<String, Value>,
    failure: Value,
    outcomes: BTreeMap<String, Value>,
    served: Vec<Row>,
    faulted: Vec<Row>,
    asked: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
struct Turn {
    engine: Vec<Value>,
    worker: Vec<Value>,
}

impl Script {
    fn spelled(&self, value: &Value) -> Value {
        match value {
            Value::Object(fields) if fields.contains_key("failure") => self.failure.clone(),
            Value::Object(fields) => fields
                .iter()
                .map(|(name, field)| match (name.as_str(), field) {
                    ("id" | "delivery", Value::String(short)) => (name.clone(), json!(format!("{short:0>32}"))),
                    ("outcome", Value::String(named)) => (name.clone(), self.outcomes.get(named).map_or(Value::Null, |outcome| self.spelled(outcome))),
                    ("payload" | "result" | "headers", _) => (name.clone(), field.clone()),
                    _ => (name.clone(), self.spelled(field)),
                })
                .collect(),
            _ => value.clone(),
        }
    }

    fn lines(&self, side: impl Fn(&Turn) -> &[Value]) -> Vec<Value> {
        let turns = [&self.served, &self.faulted, &self.asked].into_iter().flatten().flat_map(|row| &row.turns);
        let lines = turns.flat_map(side).filter(|line| !line.is_null()).map(|line| self.spelled(line));
        lines.map(|line| if line.get("outcome").is_some() { json!({ "complete": line }) } else { line }).collect()
    }
}

fn decoded<'text, T: Deserialize<'text>>(text: &'text str) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text))
}

fn declared(schema: &Value, root: &Value, path: &str) -> BTreeSet<String> {
    let schema = schema.get("$ref").and_then(Value::as_str).and_then(|reference| root.pointer(reference.trim_start_matches('#'))).unwrap_or(schema);
    let cases = ["oneOf", "anyOf"].into_iter().filter_map(|key| schema.get(key)?.as_array()).flatten().filter(|case| case.get("type").is_none_or(|kind| kind != "null"));
    let fields = schema.get("properties").and_then(Value::as_object).into_iter().flatten().flat_map(|(name, field)| declared(field, root, &format!("{path}/{name}")));
    let words = schema.get("enum").and_then(Value::as_array).into_iter().flatten().chain(schema.get("const")).filter_map(Value::as_str).map(|word| format!("{path}/{word}"));
    let found = cases.flat_map(|case| declared(case, root, path)).chain(fields).chain(words).collect::<BTreeSet<_>>();
    if found.is_empty() { BTreeSet::from([format!("{path}/*")]) } else { found }
}

fn said(line: &Value, path: &str) -> BTreeSet<String> {
    match line {
        Value::Object(fields) if !fields.is_empty() => fields.iter().flat_map(|(name, field)| said(field, &format!("{path}/{name}"))).collect(),
        Value::String(word) => BTreeSet::from([format!("{path}/{word}")]),
        _ => BTreeSet::from([format!("{path}/")]),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn the_exchange_the_sdks_play_holds_every_field_of_every_message() -> Result<(), Box<dyn Error>> {
    let script = decoded::<Script>(include_str!("../../../sdks/jobs.json"))?;
    let opening = script.opening.clone().into_iter().chain([("protocol".to_owned(), json!(protocol()))]).collect::<Value>();
    decoded::<WorkerOptions>(&opening.to_string())?;
    let (asked, answered) = (script.lines(|turn| &turn.worker), script.lines(|turn| &turn.engine));
    asked.iter().try_for_each(|line| decoded::<Request>(&line.to_string()).map(drop).map_err(|error| format!("{line}: {error}")))?;
    for (spoken, schema) in [(asked, schema_for!(Request).to_value()), (answered, schema_for!(Response).to_value())] {
        let (declared, said) = (declared(&schema, &schema, ""), spoken.iter().flat_map(|line| said(line, "")).collect::<BTreeSet<_>>());
        let is_known = |text: &&String| declared.iter().any(|field| field.starts_with(text.as_str()) || field.strip_suffix('*').is_some_and(|free| text.starts_with(free)));
        assert_eq!(said.iter().filter(|text| !is_known(text)).collect::<Vec<_>>(), Vec::<&String>::new(), "words of the script that no message holds");
        let is_played = |field: &&String| field.rsplit_once('/').is_some_and(|(place, _)| said.iter().any(|text| text.strip_prefix(place).is_some_and(|rest| rest.starts_with('/'))));
        assert_eq!(declared.iter().filter(|field| !is_played(field)).collect::<Vec<_>>(), Vec::<&String>::new(), "fields the script never holds");
    }
    Ok(())
}

#[rstest]
#[case::typescript(include_str!("../../../../sdks/typescript/zirbana/protocol.ts"))]
#[case::python(include_str!("../../../../sdks/python/zirbana/python/zirbana/_protocol.py"))]
#[case::dotnet(include_str!("../../../../sdks/dotnet/Zirbana.Engine/Protocol.g.cs"))]
fn an_sdk_ships_the_protocol_of_this_engine(#[case] shipped: &str) {
    assert!(shipped.contains(&protocol()), "`cargo xtask generate` writes {} in place of {shipped}", protocol());
}

#[rstest]
#[case::before_the_protocol_had_a_name(json!({ "source": { "url": "postgres://db.invalid/media", "name": "uploads" } }), "none")]
#[case::of_a_later_version(json!({ "protocol": "0f0f0f0f", "queue": "uploads" }), "0f0f0f0f")]
#[tokio::test]
async fn a_client_of_another_version_is_told_of_both_before_the_worker_connects(#[case] opening: Value, #[case] spoken: &str) -> Result<(), Box<dyn Error>> {
    let mut written = Vec::new();
    let refused = serve(format!("{opening}\n").as_bytes(), &mut written, pending()).await;
    let reason = refused.err().ok_or("the client was served")?.to_string();
    let engine = std::env::current_exe()?.display().to_string();
    assert!([spoken, &protocol(), &engine].iter().all(|part| reason.contains(*part)), "{reason}");
    assert_eq!(written, Vec::<u8>::new(), "lines before the refusal");
    Ok(())
}

#[tokio::test]
async fn a_worker_told_to_stop_while_it_connects_ends_at_once_though_its_database_never_answers() -> Result<(), Box<dyn Error>> {
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let opening = json!({ "protocol": protocol(), "source": { "url": format!("postgres://worker@{}/media", silent.local_addr()?), "name": "uploads" } });
    let (mut client, input) = duplex(1_024);
    client.write_all(format!("{opening}\n").as_bytes()).await?;
    let mut written = Vec::new();
    timeout(Duration::from_secs(1), serve(input, &mut written, sleep(Duration::from_millis(100)))).await??;
    assert_eq!(String::from_utf8(written)?, "\"shutdown\"\n");
    Ok(())
}
