use core::iter;
use std::collections::BTreeSet;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::errors::{Pointer, Segment};
use zirbana::project::{Document, Version};
use zirbana_project_tests::places::{Places, at, replaced};
use zirbana_project_tests::samples::documents;

type Failure = Box<dyn core::error::Error>;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_record(value: &Value) -> bool { value.as_object().is_some_and(|fields| !fields.contains_key("k0")) }

fn location(place: &Pointer, value: &Value) -> String {
    let steps = place.0.iter().map(|step| match step {
        Segment::Index(_) => "0",
        Segment::Key(key) if key.starts_with('k') && key.ends_with(|last: char| last.is_ascii_digit()) => "k",
        Segment::Key(key) => key,
    });
    steps.chain([if value.is_string() { "text" } else { "" }]).collect::<Vec<_>>().join("/")
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_document_of_every_option_reads_back_as_it_was_written() -> Result<(), Failure> {
    for stated in documents(true).into_iter().chain(documents(false)) {
        let document = Document::decode(stated.to_string().as_bytes()).map_err(|error| format!("{error}: {stated}"))?;
        let mut written = Vec::new();
        document.write_json(&mut written)?;
        assert_eq!(Document::decode(&written)?, document, "{stated}");
    }
    Ok(())
}

#[test]
fn an_unknown_option_and_a_value_of_no_form_are_refused_where_they_stand() -> Result<(), Failure> {
    let mut seen = BTreeSet::new();
    for stated in documents(false) {
        let (stated, places) = Places::of(&stated);
        for place in places.iter() {
            let value = at(&stated, place).ok_or("a place holds a value")?;
            if !seen.insert(location(place, value)) {
                continue;
            }
            let extended = value.as_object().filter(|_| is_record(value)).map(|fields| Value::from_iter(fields.clone().into_iter().chain([("undeclared".to_owned(), json!(1))])));
            let unspoken = value.as_str().map(|text| json!(format!("{text}\0")));
            for wrong in [Some(json!(-0.5)), unspoken, extended].into_iter().flatten() {
                let refusal = Document::decode(replaced(&stated, place, wrong.clone())?.to_string().as_bytes()).err().ok_or_else(|| format!("{place} took {wrong}"))?;
                let found = places.found(places.map()?.shape(&refusal)).ok_or("a position")?;
                let above = iter::successors(Some(place.clone()), |inner| inner.0.split_last().map(|(_, outer)| Pointer(outer.to_vec())));
                let record = above.into_iter().find(|held| at(&stated, held).is_some_and(is_record)).unwrap_or_default();
                assert!(place.0.starts_with(&found.0) && found.0.starts_with(&record.0), "{wrong} at {place} was refused at {found}: {refusal}");
            }
        }
    }
    Ok(())
}

#[rstest]
#[case::second_document(r#"{"schema":"<version>","backend":"tools"} 1"#, ".")]
#[case::option_twice(r#"{"schema":"<version>","backend":"tools","backend":"shops"}"#, ".")]
#[case::name_twice(r#"{"schema":"<version>","backend":"tools","local":{"postgres":{"jit":true,"jit":false}}}"#, "local.postgres")]
#[case::another_release(r#"{"schema":"<version>.1","backend":"tools"}"#, "schema")]
fn a_text_with_two_answers_or_another_schema_is_no_document(#[case] text: &str, #[case] place: &str) {
    let refusal = Document::decode(text.replace("<version>", Version::VERSION).as_bytes()).map_err(|error| error.path().to_string());
    assert_eq!(refusal.err().as_deref(), Some(place), "{text}");
}

#[rstest]
#[case::number_as_text(r#""apps":[{"id":"app:web","processes":{"web":{"port":"8080"}}}]"#, "apps[0].processes.web.port: found text, expected a whole number from 1 to 65535")]
#[case::number_out_of_range(r#""apps":[{"id":"app:web","processes":{"web":{"port":70000}}}]"#, "apps[0].processes.web.port: found integer `70000`, expected a whole number from 1 to 65535")]
#[case::empty_list(r#""apps":[{"id":"app:web","processes":{"web":{"entry":[]}}}]"#, "apps[0].processes.web.entry: the list is empty. State one item at least")]
#[case::kind_without_options(r#""state":"aws.s3""#, "state.aws.s3: this kind takes options. Write an object with the kind as its one key")]
#[case::two_kinds(r#""state":{"aws.s3":{"bucket":"a"},"cloudflare.r2":{"bucket":"b"}}"#, "state: found an object, expected an object with one key, which names its kind")]
#[case::unknown_word(r#""state":"aws.s4""#, "state: unknown word `aws.s4`, expected one of `aws.s3`, ")]
#[case::address_in_place_of_a_store(r#""state":"postgresql://studio:hush@state.internal/studio""#, "state: unknown word, expected one of `aws.s3`, ")]
#[case::option_twice(r#""local":{"postgres":{"jit":true,"jit":false}}"#, "local.postgres: duplicate key `jit`")]
#[case::text_with_nul(r#""registry":"hush\u0000""#, "registry: the text holds a NUL character")]
#[case::login_in_a_repository(r#""registry":"studio:hush@registry.internal/shop""#, "registry: the value is not an image repository, ")]
#[case::password_that_breaks_an_address(r#""state":{"postgresStore":{"url":"postgresql://studio:hush/x@state.internal/studio"}}"#, "state.postgresStore.url: the value is not ")]
#[case::secret_in_place_of_its_reference(r#""apps":[{"id":"app:web","source":{"node":{"path":"web"}},"settings":{"stripeKey":{"secret":"hush"}}}]"#, "apps[0].settings.stripeKey")]
#[case::variable_no_process_can_hold(r#""local":{"containers":[{"id":"container:cache","image":"busybox","env":{"TOKEN":"hush\u0000"}}]}"#, "local.containers[0].env.TOKEN: the text holds a NUL character")]
#[case::login_in_a_host(r#""environments":[{"id":"environment:live","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"deploy:hush@web"}}}]}]"#, "environments[0].machines[0].capacity.ssh.host: the value is not a host")]
fn a_malformed_value_is_refused_by_its_place_and_what_to_write(#[case] stated: &str, #[case] want: &str) {
    let text = format!(r#"{{"schema":"{}","backend":"tools",{stated}}}"#, Version::VERSION);
    let refusal = Document::decode(text.as_bytes()).map_or_else(|error| error.to_string(), |_| String::new());
    assert!(refusal.starts_with(want) && !refusal.contains("hush"), "{refusal}");
}
