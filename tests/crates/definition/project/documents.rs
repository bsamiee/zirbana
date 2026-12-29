use core::{error::Error, iter};
use std::collections::BTreeSet;

use itertools::Itertools;
use rstest::rstest;
use serde_json::error::Category;
use serde_json::{Value, json};
use serde_path_to_error::deserialize;
use zirbana::diagnostics::SourceMap;
use zirbana::errors::{Pointer, Segment};
use zirbana::project::{Document, Version};
use zirbana_project_tests::samples::{documents, is_entry};
use zirbana_project_tests::{places::Places, project};

// --- [FIXTURES] ------------------------------------------------------------------------

fn field<'document>(document: &'document Value, path: &[Segment]) -> Option<&'document Value> {
    path.iter().try_fold(document, |value, segment| match segment {
        Segment::Index(index) => value.get(*index),
        Segment::Key(key) => value.get(key),
    })
}

fn is_tree(path: &[Segment]) -> bool {
    match path {
        [.., Segment::Key(format), Segment::Key(value)] if value == "value" => matches!(format.as_str(), "json" | "toml"),
        [within @ .., Segment::Key(kind), _] if matches!(kind.as_str(), "object" | "array") => is_tree(within),
        _ => false,
    }
}

fn is_record(value: &Value) -> bool { value.as_object().is_some_and(|fields| !fields.keys().any(|key| is_entry(key))) }

fn assert_refused_at(document: &Value, places: &Places, sources: &SourceMap, path: &Pointer, invalid: &Value) -> Result<(), Box<dyn Error>> {
    let mut changed = document.clone();
    let field_mut = path.0.iter().try_fold(&mut changed, |value, segment| match segment {
        Segment::Index(index) => value.get_mut(*index),
        Segment::Key(key) => value.get_mut(key),
    });
    field_mut.ok_or("missing document field")?.clone_from(invalid);
    let refusal = Document::decode(changed.to_string().as_bytes()).err().ok_or_else(|| format!("{path} accepted {invalid}"))?;
    let found = places.found(sources.shape(&refusal)).ok_or("missing source position")?;
    let mut ancestors = iter::successors(Some(path.0.as_slice()), |steps| steps.split_last().map(|(_, parent)| parent));
    let record = ancestors.find(|steps| field(document, steps).is_some_and(is_record)).unwrap_or_default();
    let overlaps = path.0.starts_with(&found.0) || found.0.starts_with(&path.0);
    assert!(overlaps && found.0.starts_with(record), "{invalid} at {path} was refused at {found}: {refusal}");
    Ok(())
}

fn data_error(text: &str, expected: &Pointer, nested: Option<&str>) -> Result<String, Box<dyn Error>> {
    let refusal = Document::decode(text.as_bytes()).err().ok_or_else(|| format!("accepted an invalid value at {expected}"))?;
    let segments = refusal.path().iter().map(|part| match part {
        serde_path_to_error::Segment::Map { key } | serde_path_to_error::Segment::Enum { variant: key } => Some(Segment::Key(key.clone())),
        serde_path_to_error::Segment::Seq { index } => Some(Segment::Index(*index)),
        serde_path_to_error::Segment::Unknown => None,
    });
    let found = Pointer(segments.collect::<Option<Vec<_>>>().ok_or_else(|| format!("unknown path at {expected}"))?);
    let child = nested.map(|key| expected.join([Segment::Key(key.to_owned())]));
    assert!(&found == expected || child.as_ref() == Some(&found), "expected {expected}, got {refusal}");
    assert_eq!(refusal.inner().classify(), Category::Data, "{refusal}");
    assert!(!refusal.to_string().contains("hush"), "{refusal}");
    Ok(refusal.into_inner().to_string())
}

fn assert_reported(reason: &str, expected: &[&str]) {
    let terms = reason.split('`').skip(1).step_by(2).collect::<BTreeSet<_>>();
    let required = expected.iter().copied().collect::<BTreeSet<_>>();
    assert!(required.is_subset(&terms), "missing {:?} in {reason}", &required - &terms);
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SCHEMA]

#[test]
fn a_compatible_definition_keeps_its_sdk_build_identifier() -> Result<(), Box<dyn Error>> {
    let release = Version::VERSION.split_once('+').map_or(Version::VERSION, |(version, _)| version);
    let schema = format!("{release}+private.42");
    let document = Document::decode(json!({ "schema": schema, "backend": "shop" }).to_string().as_bytes())?;
    assert_eq!(document.schema.to_string(), schema);
    Ok(())
}

#[test]
fn schema_examples_round_trip_through_json() -> Result<(), Box<dyn Error>> {
    for stated in [true, false].into_iter().flat_map(documents) {
        let document = Document::decode(stated.to_string().as_bytes()).map_err(|error| format!("{error}: {stated}"))?;
        let mut written = Vec::new();
        document.write_json(&mut written)?;
        assert_eq!(Document::decode(&written)?, document, "{stated}");
    }
    Ok(())
}

#[test]
fn invalid_types_and_unknown_fields_point_to_their_record() -> Result<(), Box<dyn Error>> {
    let mut seen = BTreeSet::new();
    for document in documents(false) {
        let (stated, places) = Places::of(&document);
        let sources = places.map()?;
        for path in places.iter() {
            let value = field(&stated, &path.0).ok_or("missing document field")?;
            let option = path.0.iter().map(|part| match part {
                Segment::Key(key) if !is_entry(key) => Some(key.clone()),
                _ => None,
            });
            if seen.insert((option.collect_vec(), value.is_string())) {
                let nul = value.as_str().map(|text| Value::String(format!("{text}\0")));
                let extra = value.as_object().filter(|_| is_record(value)).map(|fields| Value::from_iter(fields.clone().into_iter().chain([("undeclared".to_owned(), json!(1))])));
                let mistyped = if is_tree(&path.0) { json!([]) } else { json!(-0.5) };
                let invalid = [Some(mistyped), value.is_object().then(|| json!([])), nul, extra];
                invalid.iter().flatten().try_for_each(|wrong| assert_refused_at(&stated, &places, &sources, path, wrong))?;
            }
        }
    }
    Ok(())
}

#[test]
fn excluded_values_fail_at_the_field_that_accepts_the_example() -> Result<(), Box<dyn Error>> {
    let (document, places) = Places::read(include_str!("rules/values.json"))?;
    project(&document.to_string())?;
    let sources = places.map()?;
    places.excluded.iter().try_for_each(|(path, invalid)| assert_refused_at(&document, &places, &sources, path, invalid))
}

// --- [DECODING]

#[test]
fn a_second_document_is_a_syntax_error_at_the_root() -> Result<(), Box<dyn Error>> {
    let text = format!(r#"{{"schema":"{}","backend":"tools"}} 1"#, Version::VERSION);
    let refusal = Document::decode(text.as_bytes()).err().ok_or("accepted a trailing value")?;
    assert_eq!((refusal.path().iter().count(), refusal.inner().classify()), (0, Category::Syntax), "{refusal}");
    Ok(())
}

#[rstest]
#[case::mount(json!({"mounts":{"/cache":"disk:cache"}}), json!(["mounts", "/cache"]), &["disk:cache"])]
#[case::schedule(json!({"run":{"schedule":{"cron":"75 0 * * *"}}}), json!(["run", "schedule", "cron"]), &["75 0 * * *"])]
#[case::join(json!({"env":{"NAME":{"join":{"parts":["prefix",{"join":{"parts":["value\0"]}}]}}}}), json!(["env", "NAME", "join", "parts", 1, "join", "parts", 0]), &[])]
#[case::structured_data(
    json!({"env":{"NAME":{"json":{"value":{"object":{"hosts":{"array":["db",{"base64":{"value":"value\0"}}]}}}}}}}),
    json!(["env", "NAME", "json", "value", "object", "hosts", "array", 1, "base64", "value"]), &[]
)]
#[case::structured_data_without_a_format(json!({"env":{"NAME":{"port":3000}}}), json!(["env", "NAME"]), &["json", "toml"], Some("port"))]
fn malformed_process_values_report_the_exact_source(#[case] process: Value, #[case] path: Value, #[case] reported: &[&str], #[case(default(None))] nested: Option<&str>) -> Result<(), Box<dyn Error>> {
    let document = json!({"schema":Version::VERSION, "backend":"shop", "apps":[{"id":"app:shop", "processes":{"worker":process}}]});
    let worker: Pointer = deserialize(json!(["apps", 0, "processes", "worker"]))?;
    let at = worker.join(deserialize::<_, Vec<Segment>>(path)?);
    let reason = data_error(&document.to_string(), &at, nested)?;
    assert_reported(&reason, reported);
    Ok(())
}

#[rstest]
#[case::misspelled_content(r#""mode":"0440""#, r#""contents":"x""#)]
#[case::value_beside_an_option(r#""owner":"shop""#, r#""secret":{"name":"KEY"}"#)]
fn a_file_is_refused_for_the_same_reason_in_either_order_of_its_fields(#[case] option: &str, #[case] content: &str) -> Result<(), Box<dyn Error>> {
    let reason = |fields: [&str; 2]| {
        let daemon = format!(r#"{{"id":"daemon:net","command":["net"],"files":{{"/etc/net.conf":{{{}}}}}}}"#, fields.join(","));
        let refusal = Document::decode(format!(r#"{{"schema":"{}","backend":"shop","local":{{"daemons":[{daemon}]}}}}"#, Version::VERSION).as_bytes()).err();
        refusal.map(|error| error.into_inner().to_string()).ok_or("accepted a file of two forms")
    };
    assert_eq!(reason([content, option])?, reason([option, content])?);
    Ok(())
}

#[rstest]
#[case::number_as_text(r#""apps":[{"id":"app:web","processes":{"web":{"port":"8080"}}}]"#, json!(["apps", 0, "processes", "web", "port"]), &[1, u16::MAX.into()])]
#[case::number_out_of_range(r#""apps":[{"id":"app:web","processes":{"web":{"port":70000}}}]"#, json!(["apps", 0, "processes", "web", "port"]), &[70000, 1, u16::MAX.into()])]
#[case::count_of_none(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"hostinger.vps":{"plan":"kvm-1","dataCenter":0}}}]}]"#,
    json!(["environments", 0, "machines", 0, "capacity", "hostinger.vps", "dataCenter"]), &[0, 1, u64::MAX]
)]
fn invalid_numbers_report_the_received_integer_and_allowed_range(#[case] stated: &str, #[case] path: Value, #[case] numbers: &[u64]) -> Result<(), Box<dyn Error>> {
    let reason = data_error(&format!(r#"{{"schema":"{}","backend":"tools",{stated}}}"#, Version::VERSION), &deserialize(path)?, None)?;
    let found = reason.split(|letter: char| !letter.is_ascii_digit()).filter(|part| !part.is_empty()).map(str::parse).collect::<Result<Vec<u64>, _>>()?;
    assert_eq!(found, numbers, "{reason}");
    Ok(())
}

#[rstest]
#[case::empty_list(r#""apps":[{"id":"app:web","processes":{"web":{"entry":[]}}}]"#, json!(["apps", 0, "processes", "web", "entry"]))]
#[case::list_in_place_of_a_record(r#""local":[]"#, json!(["local"]))]
#[case::fields_of_a_record_in_order(r#""apps":[{"id":"app:web","source":{"node":["./web"]}}]"#, json!(["apps", 0, "source", "node"]))]
#[case::kind_without_options(r#""state":"aws.s3""#, json!(["state", "aws.s3"]))]
#[case::two_kinds(r#""state":{"aws.s3":{"bucket":"a"},"cloudflare.r2":{"bucket":"b"}}"#, json!(["state"]))]
#[case::message_keyword_no_type_states(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"object","properties":{"id":{"type":"string","pattern":"^a"}}}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message", "properties", "id", "pattern"]), &["pattern", "type"]
)]
#[case::message_of_any_value(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"properties":{"id":{}}}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message", "properties", "id"]), &["type", "anyOf"]
)]
#[case::message_of_any_fields(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"object"}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message"]), &["properties", "additionalProperties"]
)]
#[case::message_of_two_types(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"string","items":{"type":"string"}}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message"]), &["type"]
)]
#[case::message_whose_type_excludes_its_values(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"integer","enum":["open"]}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message"]), &["type"]
)]
#[case::message_without_a_required_field(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"object","properties":{},"required":["id"]}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message"]), &["required", "properties"]
)]
#[case::message_of_a_definition_it_lacks(
    r##""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"$defs":{"Item":{"type":"string"}},"type":"array","items":{"$ref":"#/$defs/Line"}}}}}}]"##,
    json!(["apps", 0, "resources", "sent", "queue", "message"]), &["Line", "$defs"]
)]
#[case::message_that_stands_for_itself(
    r##""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"$defs":{"Line":{"anyOf":[{"type":"null"},{"$ref":"#"}]}},"$ref":"#/$defs/Line"}}}}}]"##,
    json!(["apps", 0, "resources", "sent", "queue", "message"])
)]
#[case::message_reference_to_another_document(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"array","items":{"$ref":"line.json"}}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message", "items", "$ref"]), &["#", "line.json"]
)]
#[case::message_definitions_out_of_reach(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"array","items":{"$defs":{"Line":{"type":"string"}},"type":"string"}}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message", "items"]), &["$defs"]
)]
#[case::message_whose_type_has_no_fields(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"string","additionalProperties":false}}}}}]"#,
    json!(["apps", 0, "resources", "sent", "queue", "message"]), &["type"]
)]
#[case::unknown_word(r#""state":"aws.s4""#, json!(["state"]), &["aws.s4", "aws.s3"])]
#[case::address_in_place_of_a_store(r#""state":"postgresql://studio:hush@state.internal/studio""#, json!(["state"]), &["aws.s3"])]
#[case::option_twice(r#""local":{"postgres":{"jit":true,"jit":false}}"#, json!(["local", "postgres"]), &["jit"])]
#[case::text_with_nul(r#""registry":"hush\u0000""#, json!(["registry"]))]
#[case::login_in_a_repository(r#""registry":"studio:hush@registry.internal/shop""#, json!(["registry"]))]
#[case::password_that_breaks_an_address(
    r#""state":{"postgresStore":{"url":"postgresql://studio:hush/x@state.internal/studio"}}"#,
    json!(["state", "postgresStore", "url"])
)]
#[case::secret_in_place_of_its_reference(
    r#""apps":[{"id":"app:web","source":{"node":{"path":"web"}},"settings":{"stripeKey":{"secret":"hush"}}}]"#,
    json!(["apps", 0, "settings", "stripeKey"]), &[], Some("secret")
)]
#[case::variable_no_process_can_hold(
    r#""local":{"containers":[{"id":"container:cache","image":"busybox","env":{"TOKEN":"hush\u0000"}}]}"#,
    json!(["local", "containers", 0, "env", "TOKEN"])
)]
#[case::login_in_a_host(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"deploy:hush@web"}}}]}]"#,
    json!(["environments", 0, "machines", 0, "capacity", "ssh", "host"])
)]
#[case::login_in_a_user(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"web","user":"deploy:hush"}}}]}]"#,
    json!(["environments", 0, "machines", 0, "capacity", "ssh", "user"])
)]
#[case::login_in_a_folder(
    r#""apps":[{"id":"app:web","source":{"dotnet":{"path":"https://studio:hush@git.internal/web"}}}]"#,
    json!(["apps", 0, "source", "dotnet", "path"])
)]
#[case::value_beside_the_name_of_a_build_secret(
    r#""apps":[{"id":"app:web","source":{"python":{"path":"web","secrets":{"TOKEN=hush":{"secret":{}}}}}}]"#,
    json!(["apps", 0, "source", "python", "secrets"])
)]
#[case::credential_in_place_of_its_prefix(r#""state":{"aws.s3":{"bucket":"b","credential":"hush/7"}}"#, json!(["state", "aws.s3", "credential"]))]
#[case::value_in_the_name_of_a_variable(
    r#""local":{"containers":[{"id":"container:cache","image":"busybox","env":{"TOKEN=hush":""}}]}"#,
    json!(["local", "containers", 0, "env"])
)]
#[case::value_before_a_program(r#""local":{"daemons":[{"id":"daemon:sync","command":["TOKEN=hush /srv/sync"]}]}"#, json!(["local", "daemons", 0, "command"]))]
#[case::password_of_a_probe(
    r#""local":{"containers":[{"id":"container:cache","image":"valkey","keep":{"ready":{"tcp":6379,"exec":["valkey-cli","-a","hush","ping"]}}}]}"#,
    json!(["local", "containers", 0, "keep", "ready"])
)]
#[case::query_of_a_probe(
    r#""local":{"containers":[{"id":"container:cache","image":"valkey","keep":{"ready":{"http":"health?token=hush"}}}]}"#,
    json!(["local", "containers", 0, "keep", "ready", "http"])
)]
#[case::private_key_in_place_of_a_public_one(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"web"}},"connection":{"host":{"hostKey":"-----BEGIN OPENSSH PRIVATE KEY-----\nhush\n"}}}]}]"#,
    json!(["environments", 0, "machines", 0, "connection", "host", "hostKey"])
)]
fn decode_errors_name_the_field_and_expected_value_without_disclosing_credentials(
    #[case] stated: &str,
    #[case] path: Value,
    #[case(default(&[]))] reported: &[&str],
    #[case(default(None))] nested: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let reason = data_error(&format!(r#"{{"schema":"{}","backend":"tools",{stated}}}"#, Version::VERSION), &deserialize(path)?, nested)?;
    assert_reported(&reason, reported);
    Ok(())
}
