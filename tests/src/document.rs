//! Documents: what `document` decodes into its model, and what it refuses by field.

use rstest::rstest;
use zirbana_document::{Document, DocumentError, Schema, decoded};
use zirbana_types::{Kind, Name, Refusal, Rule};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

#[test]
fn smallest_document_decodes_to_its_release_and_backend_name() -> Result<(), Box<dyn core::error::Error>> {
    let document = decoded(format!("{{\"schema\":\"{ENGINE}\",\"backend\":\"tools\"}} \n\t").as_bytes())?;
    let want = Document { schema: Schema, backend: Name::try_new("tools")?, local: None, apps: Vec::new() };
    assert_eq!(document, want, "the smallest document, JSON whitespace after it");
    Ok(())
}

#[rstest]
#[case::one_letter("a")]
#[case::digits_and_hyphen_inside("to-ols1")]
#[case::sixty_three_characters("a23456789012345678901234567890123456789012345678901234567890123")]
fn name_within_the_rule_is_kept_unchanged(#[case] name: &str) -> Result<(), Refusal> {
    assert_eq!(Name::try_new(name)?.as_ref(), name, "a letter, then lowercase letters, digits, and inner hyphens, 63 characters at most");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::sixty_four_characters("a234567890123456789012345678901234567890123456789012345678901234")]
#[case::uppercase_first("Tools")]
#[case::uppercase_inside("toOls")]
#[case::leading_digit("9tools")]
#[case::leading_hyphen("-tools")]
#[case::trailing_hyphen("tools-")]
#[case::underscore("to_ols")]
#[case::non_ascii("töols")]
fn name_outside_the_rule_is_refused_as_written(#[case] name: &str) {
    assert_eq!(Name::try_new(name).map(|_| ()), Err(Refusal::Value { rule: Rule::Name, found: name.to_owned() }), "name: {name:?}");
}

#[test]
fn schema_of_another_release_is_refused_as_written() {
    assert_eq!(Schema::try_from(ENGINE.to_owned()), Ok(Schema), "the engine's own release");
    assert_eq!(Schema::try_from("9.9.9".to_owned()), Err(Refusal::Value { rule: Rule::Schema, found: "9.9.9".to_owned() }), "a release no engine of this version printed");
}

#[test]
fn refusal_states_what_was_found_and_what_is_accepted() {
    assert_eq!(
        Refusal::Value { rule: Rule::Name, found: "Tools".to_owned() }.to_string(),
        "`Tools` is not a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, 63 characters at most",
        "the rule in words"
    );
    assert_eq!(Refusal::Value { rule: Rule::Schema, found: "9.9.9".to_owned() }.to_string(), format!("`9.9.9` is not the schema of this engine, `{ENGINE}`"), "both releases");
}

#[test]
fn refused_name_is_printed_as_its_refusal_alone() {
    let printed = decoded(format!(r#"{{"schema":"{ENGINE}","backend":"Tools"}}"#).as_bytes()).map(|_| ()).map_err(|error| error.to_string());
    let refusal = Refusal::Value { rule: Rule::Name, found: "Tools".to_owned() };
    assert!(printed.as_ref().is_err_and(|text| text.starts_with(&format!("backend: {refusal} at line 1 column "))), "the path, the refusal, and its place, nothing between: {printed:?}");
}

#[rstest]
#[case::unknown_key(r#"{"schema":"ENGINE","backend":"tools","extra":1}"#, "extra")]
#[case::refused_name(r#"{"schema":"ENGINE","backend":"Tools"}"#, "backend")]
#[case::refused_schema(r#"{"schema":"9.9.9","backend":"tools"}"#, "schema")]
#[case::prerelease_of_the_engine(r#"{"schema":"ENGINE-rc.1","backend":"tools"}"#, "schema")]
#[case::empty_schema(r#"{"schema":"","backend":"tools"}"#, "schema")]
#[case::missing_backend(r#"{"schema":"ENGINE"}"#, ".")]
#[case::missing_schema(r#"{"backend":"tools"}"#, ".")]
#[case::input_after_the_document(r#"{"schema":"ENGINE","backend":"tools"} 1"#, ".")]
#[case::document_as_a_list(r#"["ENGINE","tools",null,[]]"#, ".")]
#[case::local_as_a_list(r#"{"schema":"ENGINE","backend":"tools","local":[null,[],[]]}"#, "local")]
fn refused_document_names_the_path_of_its_fault(#[case] document: &str, #[case] path: &str) {
    let refused = decoded(document.replace("ENGINE", ENGINE).as_bytes()).map(|_| ()).map_err(|error| match error {
        DocumentError::Shape(source) => Some(source.path().to_string()),
        DocumentError::Rules(_) => None,
    });
    assert_eq!(refused, Err(Some(path.to_owned())), "document: {document}");
}

#[test]
fn rules_broken_under_local_and_under_apps_are_reported_together() -> Result<(), Box<dyn core::error::Error>> {
    let document = format!(
        r#"{{"schema":"{ENGINE}","backend":"tools",
            "local":{{"containers":[{{"id":"container:proxy","image":"<old>"}},{{"id":"container:proxy","image":"<new>"}}]}},
            "apps":[{{"id":"app:portal","source":{{"files":{{"folder":"public"}}}}}},{{"id":"app:portal","source":{{"files":{{"folder":"manual"}}}}}}]}}"#
    );
    let (proxy, portal) = (Name::try_new("proxy")?, Name::try_new("portal")?);
    let want = [Refusal::Repeated { kind: Kind::Container, name: proxy }, Refusal::Repeated { kind: Kind::App, name: portal }];
    let got = match decoded(document.as_bytes()) {
        Err(DocumentError::Rules(refusals)) => Vec::from(refusals),
        Ok(_) => Vec::new(),
        Err(DocumentError::Shape(source)) => return Err(source.into()),
    };
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "each subject, in any order: got {got:?}");
    Ok(())
}
