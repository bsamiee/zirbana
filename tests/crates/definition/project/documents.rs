use core::{error::Error, iter};
use std::collections::BTreeSet;

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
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
                let invalid = [Some(json!(-0.5)), value.is_object().then(|| json!([])), nul, extra];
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

#[rstest]
#[case::second_document(r#"{"schema":"<version>","backend":"tools"} 1"#, ".")]
#[case::name_twice(r#"{"schema":"<version>","backend":"tools","local":{"postgres":{"jit":true,"jit":false}}}"#, "local.postgres")]
fn decoding_rejects_trailing_values_and_duplicate_keys(#[case] text: &str, #[case] place: &str) {
    let path = Document::decode(text.replace("<version>", Version::VERSION).as_bytes()).err().map(|error| error.path().to_string());
    assert_eq!(path.as_deref(), Some(place), "{text}");
}

#[rstest]
#[case::mount(json!({"mounts":{"/cache":"disk:cache"}}), "mounts./cache: `disk:cache` is not an identity written `volume:<name>`")]
#[case::schedule(json!({"run":{"schedule":{"cron":"75 0 * * *"}}}), "run.schedule.cron: cron expression `75 0 * * *` is refused")]
#[case::join(json!({"env":{"NAME":{"join":{"parts":["prefix",{"join":{"parts":["value\0"]}}]}}}}),
    "env.NAME.join.parts[1].join.parts[0]: the text holds a NUL character")]
fn malformed_process_values_report_the_exact_source(#[case] process: Value, #[case] reason: &str) {
    let document = json!({"schema":Version::VERSION, "backend":"shop", "apps":[{"id":"app:shop", "processes":{"worker":process}}]});
    let refusal = Document::decode(document.to_string().as_bytes()).err().map(|error| error.to_string());
    assert_eq!(refusal, Some(format!("apps[0].processes.worker.{reason}")));
}

#[rstest]
#[case::number_as_text(r#""apps":[{"id":"app:web","processes":{"web":{"port":"8080"}}}]"#, "apps[0].processes.web.port: found text, expected a whole number from 1 to 65535")]
#[case::number_out_of_range(r#""apps":[{"id":"app:web","processes":{"web":{"port":70000}}}]"#, "apps[0].processes.web.port: found integer `70000`, expected a whole number from 1 to 65535")]
#[case::count_of_none(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"hostinger.vps":{"plan":"kvm-1","dataCenter":0}}}]}]"#,
    "environments[0].machines[0].capacity.hostinger.vps.dataCenter: found integer `0`, expected a whole number from 1 to 18446744073709551615"
)]
#[case::empty_list(r#""apps":[{"id":"app:web","processes":{"web":{"entry":[]}}}]"#, "apps[0].processes.web.entry: the list is empty. State one item at least")]
#[case::list_in_place_of_a_record(r#""local":[]"#, "local: found a list, expected an object")]
#[case::fields_of_a_record_in_order(r#""apps":[{"id":"app:web","source":{"node":["./web"]}}]"#, "apps[0].source.node: found a list, expected an object")]
#[case::kind_without_options(r#""state":"aws.s3""#, "state.aws.s3: this kind takes options. Write an object with the kind as its one key")]
#[case::two_kinds(r#""state":{"aws.s3":{"bucket":"a"},"cloudflare.r2":{"bucket":"b"}}"#, "state: found an object, expected an object with one key, which names its kind")]
#[case::message_keyword_no_type_states(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"object","properties":{"id":{"type":"string","pattern":"^a"}}}}}}}]"#,
    "apps[0].resources.sent.queue.message.properties.id.pattern: unknown field `pattern`, expected one of "
)]
#[case::message_of_any_value(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"properties":{"id":{}}}}}}}]"#,
    "apps[0].resources.sent.queue.message.properties.id: states no type. "
)]
#[case::message_of_any_fields(r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"object"}}}}}]"#, "apps[0].resources.sent.queue.message: is an object of any fields. ")]
#[case::message_of_two_types(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"string","items":{"type":"string"}}}}}}]"#,
    "apps[0].resources.sent.queue.message: states a `type` that its other keywords contradict"
)]
#[case::message_whose_type_excludes_its_values(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"integer","enum":["open"]}}}}}]"#,
    "apps[0].resources.sent.queue.message: states a `type` that its other keywords contradict"
)]
#[case::message_without_a_required_field(
    r#""apps":[{"id":"app:web","resources":{"sent":{"queue":{"message":{"type":"object","properties":{},"required":["id"]}}}}}]"#,
    "apps[0].resources.sent.queue.message: lists a name under `required` that its `properties` lack"
)]
#[case::unknown_word(r#""state":"aws.s4""#, "state: unknown word `aws.s4`, expected one of `aws.s3`, ")]
#[case::address_in_place_of_a_store(r#""state":"postgresql://studio:hush@state.internal/studio""#, "state: unknown word, expected one of `aws.s3`, ")]
#[case::option_twice(r#""local":{"postgres":{"jit":true,"jit":false}}"#, "local.postgres: duplicate key `jit`")]
#[case::text_with_nul(r#""registry":"hush\u0000""#, "registry: the text holds a NUL character")]
#[case::login_in_a_repository(r#""registry":"studio:hush@registry.internal/shop""#, "registry: the value is not an image repository, ")]
#[case::password_that_breaks_an_address(r#""state":{"postgresStore":{"url":"postgresql://studio:hush/x@state.internal/studio"}}"#, "state.postgresStore.url: the value is not ")]
#[case::secret_in_place_of_its_reference(r#""apps":[{"id":"app:web","source":{"node":{"path":"web"}},"settings":{"stripeKey":{"secret":"hush"}}}]"#, "apps[0].settings.stripeKey")]
#[case::variable_no_process_can_hold(
    r#""local":{"containers":[{"id":"container:cache","image":"busybox","env":{"TOKEN":"hush\u0000"}}]}"#,
    "local.containers[0].env.TOKEN: the text holds a NUL character"
)]
#[case::login_in_a_host(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"deploy:hush@web"}}}]}]"#,
    "environments[0].machines[0].capacity.ssh.host: the value is not a host"
)]
#[case::login_in_a_user(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"web","user":"deploy:hush"}}}]}]"#,
    "environments[0].machines[0].capacity.ssh.user: the value is not a user name"
)]
#[case::login_in_a_folder(r#""apps":[{"id":"app:web","source":{"dotnet":{"path":"https://studio:hush@git.internal/web"}}}]"#, "apps[0].source.dotnet.path: the value is not a path")]
#[case::value_beside_the_name_of_a_build_secret(
    r#""apps":[{"id":"app:web","source":{"python":{"path":"web","secrets":["TOKEN=hush"]}}}]"#,
    "apps[0].source.python.secrets[0]: the value is not a variable name"
)]
#[case::credential_in_place_of_its_prefix(r#""state":{"aws.s3":{"bucket":"b","credential":"hush/7"}}"#, "state.aws.s3.credential: the value is not a variable name")]
#[case::value_in_the_name_of_a_variable(
    r#""local":{"containers":[{"id":"container:cache","image":"busybox","env":{"TOKEN=hush":""}}]}"#,
    "local.containers[0].env: the value is not a container's variable name"
)]
#[case::value_before_a_program(r#""local":{"daemons":[{"id":"daemon:sync","command":["TOKEN=hush /srv/sync"]}]}"#, "local.daemons[0].command: the value is not a program")]
#[case::password_of_a_probe(
    r#""local":{"containers":[{"id":"container:cache","image":"valkey","keep":{"ready":{"tcp":6379,"exec":["valkey-cli","-a","hush","ping"]}}}]}"#,
    "local.containers[0].keep.ready: the value is not one probe"
)]
#[case::query_of_a_probe(
    r#""local":{"containers":[{"id":"container:cache","image":"valkey","keep":{"ready":{"http":"health?token=hush"}}}]}"#,
    "local.containers[0].keep.ready.http: the value is not where"
)]
#[case::private_key_in_place_of_a_public_one(
    r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"web"}},"connection":{"host":{"hostKey":"-----BEGIN OPENSSH PRIVATE KEY-----\nhush\n"}}}]}]"#,
    "environments[0].machines[0].connection.host.hostKey: the value is not the content of an OpenSSH public key"
)]
fn decode_errors_name_the_field_and_expected_value_without_disclosing_credentials(#[case] stated: &str, #[case] want: &str) {
    let text = format!(r#"{{"schema":"{}","backend":"tools",{stated}}}"#, Version::VERSION);
    let refusal = Document::decode(text.as_bytes()).map_or_else(|error| error.to_string(), |_| String::new());
    assert!(refusal.starts_with(want) && !refusal.contains("hush"), "{refusal}");
}
