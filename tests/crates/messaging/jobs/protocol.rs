use core::future::pending;
use std::collections::BTreeSet;

use rstest::rstest;
use schemars::schema_for;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use zirbana_jobs::bindings::{Request, Response, WorkerOptions, protocol, serve};

// --- [FIXTURES] ------------------------------------------------------------------------

const SCRIPT: &str = include_str!("../../../sdks/jobs.json");

fn decoded<T: DeserializeOwned>(line: &Value) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(line) }

fn spelled(value: &Value, script: &Value) -> Value {
    match value {
        Value::Object(fields) if fields.contains_key("failure") => script["failure"].clone(),
        Value::Object(fields) => fields
            .iter()
            .map(|(name, field)| match (name.as_str(), field) {
                ("id" | "delivery", Value::String(short)) => (name.clone(), json!(format!("{short:0>32}"))),
                ("outcome", Value::String(named)) => (name.clone(), spelled(&script["outcomes"][named], script)),
                ("payload" | "result" | "headers", _) => (name.clone(), field.clone()),
                _ => (name.clone(), spelled(field, script)),
            })
            .collect(),
        _ => value.clone(),
    }
}

fn lines(script: &Value, side: &str) -> Vec<Value> {
    let rows = ["served", "faulted", "asked"].into_iter().filter_map(|part| script[part].as_array()).flatten();
    let turns = rows.filter_map(|row| row["turns"].as_array()).flatten();
    turns.filter_map(|turn| turn[side].as_array()).flatten().filter(|line| !line.is_null()).map(|line| spelled(line, script)).map(|line| if line["outcome"].is_null() { line } else { json!({ "complete": line }) }).collect()
}

fn declared(schema: &Value, root: &Value, path: &str) -> BTreeSet<String> {
    let schema = schema["$ref"].as_str().and_then(|reference| root.pointer(reference.trim_start_matches('#'))).unwrap_or(schema);
    let cases = ["oneOf", "anyOf"].into_iter().filter_map(|key| schema[key].as_array()).flatten().filter(|case| case["type"] != "null");
    let named = schema["properties"].as_object().into_iter().flatten().flat_map(|(name, field)| declared(field, root, &format!("{path}/{name}")));
    let words = schema["enum"].as_array().into_iter().flatten().chain([&schema["const"]]).filter_map(Value::as_str).map(|word| format!("{path}/{word}"));
    let found = cases.flat_map(|case| declared(case, root, path)).chain(named).chain(words).collect::<BTreeSet<_>>();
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
fn the_exchange_the_sdks_play_holds_every_message_as_the_engine_has_it() -> Result<(), Box<dyn core::error::Error>> {
    let script = serde_json::from_str::<Value>(SCRIPT)?;
    let mut opening = script["opening"].clone();
    opening["protocol"] = json!(protocol());
    decoded::<WorkerOptions>(&opening)?;
    let (asked, answered) = (lines(&script, "worker"), lines(&script, "engine"));
    asked.iter().try_for_each(|line| decoded::<Request>(line).map(drop).map_err(|error| format!("{line}: {error}")))?;
    for (spoken, schema) in [(asked, schema_for!(Request).to_value()), (answered, schema_for!(Response).to_value())] {
        let (declared, said) = (declared(&schema, &schema, ""), spoken.iter().flat_map(|line| said(line, "")).collect::<BTreeSet<_>>());
        let is_known = |text: &&String| declared.contains(*text) || declared.iter().filter_map(|field| field.strip_suffix('*')).any(|free| text.starts_with(free));
        assert_eq!(said.iter().filter(|text| !is_known(text)).collect::<Vec<_>>(), Vec::<&String>::new(), "said by an SDK's peer alone");
        let is_played = |field: &&String| field.rfind('/').is_some_and(|end| said.iter().any(|text| text.starts_with(&field[..=end])));
        assert_eq!(declared.iter().filter(|field| !is_played(field)).collect::<Vec<_>>(), Vec::<&String>::new(), "a field no SDK is held to");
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
#[case::before_protocols_had_a_name(json!({ "source": { "url": "postgres://db.invalid/media", "name": "uploads" } }), "none")]
#[case::of_a_later_version(json!({ "protocol": "0f0f0f0f", "queue": "uploads" }), "0f0f0f0f")]
#[tokio::test]
async fn a_client_of_another_version_is_told_of_both_before_the_worker_connects(#[case] opening: Value, #[case] spoken: &str) {
    let mut written = Vec::new();
    let reason = serve(format!("{opening}\n").as_bytes(), &mut written, pending()).await.err().map(|error| error.to_string()).unwrap_or_default();
    let engine = std::env::current_exe().unwrap_or_default().display().to_string();
    assert!([spoken, &protocol(), &engine].iter().all(|part| reason.contains(*part)), "{reason}");
    assert_eq!(written, Vec::<u8>::new());
}
