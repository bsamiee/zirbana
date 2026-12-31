use core::{error::Error, iter};
use std::collections::BTreeSet;

use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::diagnostics::SourceMap;
use zirbana::errors::{Pointer, Segment};
use zirbana::project::{Document, Version};
use zirbana_project_tests::decode;
use zirbana_project_tests::samples::{documents, is_entry};

use crate::places::Places;

// --- [FIXTURES] ------------------------------------------------------------------------

fn pointer(path: &[Segment]) -> String {
    let steps = path.iter().map(|segment| match segment {
        Segment::Index(index) => format!("/{index}"),
        Segment::Key(key) => format!("/{}", key.replace('~', "~0").replace('/', "~1")),
    });
    steps.collect()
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
    changed.pointer_mut(&pointer(&path.0)).ok_or("missing document field")?.clone_from(invalid);
    let refusal = Document::decode(changed.to_string().as_bytes()).err().ok_or_else(|| format!("{path} accepted {invalid}"))?;
    let found = places.found(sources.shape(&refusal)).ok_or("missing source position")?;
    let mut ancestors = iter::successors(Some(path.0.as_slice()), |steps| steps.split_last().map(|(_, parent)| parent));
    let record = ancestors.find(|steps| document.pointer(&pointer(steps)).is_some_and(is_record)).unwrap_or_default();
    let overlaps = path.0.starts_with(&found.0) || found.0.starts_with(&path.0);
    assert!(overlaps && found.0.starts_with(record), "{invalid} at {path} was refused at {found}: {refusal}");
    assert!(!format!("{refusal:?}").contains("hush"), "the refusal at {path} repeats a credential: {refusal}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn schema_examples_round_trip_through_json() -> Result<(), Box<dyn Error>> {
    for stated in documents() {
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
    for document in documents() {
        let (stated, places) = Places::of(&document);
        let sources = places.map()?;
        for path in places.iter() {
            let value = stated.pointer(&pointer(&path.0)).ok_or("missing document field")?;
            let option = path.0.iter().map(|part| match part {
                Segment::Key(key) if !is_entry(key) => Some(key.clone()),
                _ => None,
            });
            if seen.insert((option.collect_vec(), value.is_string())) {
                let nul = value.as_str().map(|text| Value::String(format!("{text}\0")));
                let record = value.as_object().filter(|_| is_record(value));
                let extra = record.map(|fields| Value::from_iter(fields.clone().into_iter().chain([("undeclared".to_owned(), json!(1))])));
                let mistyped = if is_tree(&path.0) { json!([]) } else { json!(-0.5) };
                let invalid = [Some(mistyped), value.is_object().then(|| json!([])), nul, extra];
                invalid.iter().flatten().try_for_each(|wrong| assert_refused_at(&stated, &places, &sources, path, wrong))?;
            }
        }
    }
    Ok(())
}

#[test]
fn excluded_values_fail_at_the_field_that_accepts_the_example_and_no_credential_is_repeated() -> Result<(), Box<dyn Error>> {
    let (document, places) = Places::read(include_str!("rules/values.json"))?;
    let admitted = json!(decode(&document.to_string())?);
    let message = "/apps/1/resources/sent/queue/message";
    assert_eq!(admitted.pointer(message), document.pointer(message), "with a keyword that only the tool of the team knows");
    let sources = places.map()?;
    places.excluded.iter().try_for_each(|(path, invalid)| assert_refused_at(&document, &places, &sources, path, invalid))
}

#[rstest]
#[case::option(r#""local":{"postgres":{"jit":true,"jit":false}}"#, "local.postgres")]
#[case::document(r#""timeout":"1h"} {"backend":"other""#, ".")]
fn text_that_states_something_twice_is_refused_where_it_does(#[case] stated: &str, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let text = format!(r#"{{"schema":"{}","backend":"studio",{stated}}}"#, Version::VERSION);
    let refusal = Document::decode(text.as_bytes()).err().ok_or("accepted both")?;
    assert_eq!(refusal.path().to_string(), want, "{refusal}");
    Ok(())
}
