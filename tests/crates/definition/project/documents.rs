use core::iter;
use std::collections::BTreeSet;

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::errors::{Pointer, Segment};
use zirbana::project::{Document, Version};
use zirbana_project_tests::places::Places;
use zirbana_project_tests::project;
use zirbana_project_tests::samples::{documents, is_entry};

type Failure = Box<dyn core::error::Error>;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn path(steps: &[Segment]) -> String {
    let written = steps.iter().format_with("", |step, write| match step {
        Segment::Index(index) => write(&format_args!("/{index}")),
        Segment::Key(key) => write(&format_args!("/{key}")),
    });
    written.to_string()
}

fn option(place: &Pointer) -> Vec<Segment> {
    let named = |step: &Segment| matches!(step, Segment::Key(key) if !is_entry(key));
    place.0.iter().map(|step| if named(step) { step.clone() } else { Segment::Index(0) }).collect()
}

fn is_record(value: &Value) -> bool { value.as_object().is_some_and(|fields| !fields.keys().any(|key| is_entry(key))) }

fn assert_refused_at(place: &Pointer, wrong: &Value, stated: &Value, places: &Places) -> Result<(), Failure> {
    let mut changed = stated.clone();
    *changed.pointer_mut(&path(&place.0)).ok_or("a place holds a value")? = wrong.clone();
    let refusal = Document::decode(changed.to_string().as_bytes()).err().ok_or_else(|| format!("{place} took {wrong}"))?;
    let found = places.found(places.map()?.shape(&refusal)).ok_or("a refusal has a position")?;
    let holds_record = |steps: &&[Segment]| stated.pointer(&path(steps)).is_some_and(is_record);
    let record = iter::successors(Some(place.0.as_slice()), |steps| steps.split_last().map(|(_, above)| above)).find(holds_record).unwrap_or_default();
    assert!(place.0.starts_with(&found.0) && found.0.starts_with(record), "{wrong} at {place} was refused at {found}: {refusal}");
    Ok(())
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
    for document in documents(false) {
        let (stated, places) = Places::of(&document);
        for place in places.iter() {
            let value = stated.pointer(&path(&place.0)).ok_or("a place holds a value")?;
            if seen.insert((option(place), value.is_string())) {
                let unspoken = value.as_str().map(|text| json!(format!("{text}\0")));
                let extended = value.as_object().filter(|_| is_record(value)).map(|fields| Value::from_iter(fields.clone().into_iter().chain([("undeclared".to_owned(), json!(1))])));
                iter::once(json!(0.5)).chain(unspoken).chain(extended).try_for_each(|wrong| assert_refused_at(place, &wrong, &stated, &places))?;
            }
        }
    }
    Ok(())
}

#[test]
fn a_value_its_rule_excludes_is_refused_beside_one_it_admits() -> Result<(), Failure> {
    let (admitted, places) = Places::read(include_str!("rules/values.json"))?;
    project(&admitted.to_string())?;
    places.excluded.iter().try_for_each(|(place, wrong)| assert_refused_at(place, wrong, &admitted, &places))
}

#[rstest]
#[case::second_document(r#"{"schema":"<version>","backend":"tools"} 1"#, ".")]
#[case::name_twice(r#"{"schema":"<version>","backend":"tools","local":{"postgres":{"jit":true,"jit":false}}}"#, "local.postgres")]
fn a_text_with_two_answers_is_no_document(#[case] text: &str, #[case] place: &str) {
    let refusal = Document::decode(text.replace("<version>", Version::VERSION).as_bytes()).map_err(|error| error.path().to_string());
    assert_eq!(refusal.err().as_deref(), Some(place), "{text}");
}
