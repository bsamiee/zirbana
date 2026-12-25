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
            for wrong in [Some(json!(0.5)), unspoken, extended].into_iter().flatten() {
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
