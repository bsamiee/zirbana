mod apps;
mod catalog;
mod environments;
mod identity;
mod keep;
mod local;
mod vendors;

use core::assert_matches;

use nonempty_collections::NEVec;
use rstest::rstest;
use serde_path_to_error::Error;
use zirbana_document::definition::{Document, Schema};
use zirbana_document::error::{DocumentError, Refusal, Rule, Subject};
use zirbana_document::identity::Kind;
use zirbana_document::names::Name;

pub(crate) fn decode(text: &str) -> Result<Document, DocumentError> { Document::validated(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes()) }

pub(crate) fn checked(text: &str) -> Result<Result<Document, NEVec<Refusal>>, Error<serde_json::Error>> {
    match decode(text) {
        Ok(document) => Ok(Ok(document)),
        Err(DocumentError::Rules { document: _, refusals }) => Ok(Err(refusals)),
        Err(DocumentError::Shape(source)) => Err(source),
    }
}

#[track_caller]
pub(crate) fn assert_refusals<T>(text: &str, check: impl FnOnce(&str) -> Result<Result<T, NEVec<Refusal>>, Error<serde_json::Error>>, want: &[Refusal], context: &str) {
    let ordered = |mut refusals: Vec<Refusal>| {
        refusals.sort_by_cached_key(|refusal| format!("{refusal:?}"));
        refusals
    };
    let refused = check(text).map(|checked| checked.map_or_else(|refusals| ordered(refusals.into()), |_| Vec::new()));
    assert_eq!(refused.map_err(|cause| cause.to_string()), Ok(ordered(want.to_vec())), "{context}: {text}");
}

#[track_caller]
fn assert_refused_at(text: &str, path: &str, reason: &str) {
    let got = decode(text);
    assert_matches!(
        got, Err(DocumentError::Shape(error)) if error.path().to_string() == path && error.inner().to_string().starts_with(reason),
        "{text}\nExpected {path}: {reason}"
    );
}

pub(crate) fn thing(kind: Kind, name: &str) -> Result<Subject, Refusal> { Name::try_new(name).map(|name| Subject::Thing { kind, name }) }

#[rstest]
#[case::bare_with_whitespace_after_it("{\"schema\":\"<version>\",\"backend\":\"tools\"} \n\t")]
#[case::every_list_empty_and_local_empty(r#"{"schema":"<version>","backend":"tools","forms":[],"local":{},"apps":[],"environments":[]}"#)]
fn smallest_document_decodes_to_its_release_and_backend_name(#[case] text: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = Document { schema: Schema, backend: Name::try_new("tools")?, .. };
    assert_eq!(decode(text)?, want, "an empty list and an empty `local` equal each left out: {text}");
    Ok(())
}

#[rstest]
#[case::friendly_form("1h 30m")]
#[case::iso_8601("PT1H30M")]
fn run_timeout_decodes_to_its_length(#[case] stated: &str) -> Result<(), DocumentError> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","timeout":"{stated}"}}"#))?;
    assert_eq!(document.timeout.map(core::time::Duration::from), Some(core::time::Duration::from_mins(90)), "`{stated}` is ninety minutes");
    Ok(())
}

#[rstest]
#[case::one_letter("a")]
#[case::digits_and_hyphens_apart_inside("to-ol-s1")]
#[case::sixty_three_characters("a23456789012345678901234567890123456789012345678901234567890123")]
fn backend_name_within_the_rule_is_kept_as_written(#[case] name: &str) -> Result<(), DocumentError> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"{name}"}}"#))?;
    assert_eq!(document.backend.as_ref(), name, "a name the rule admits is held as written");
    Ok(())
}

#[rstest]
#[case::empty_name(r#"{"schema":"<version>","backend":""}"#, "backend", Rule::Name, "")]
#[case::sixty_four_characters(
    r#"{"schema":"<version>","backend":"a234567890123456789012345678901234567890123456789012345678901234"}"#,
    "backend",
    Rule::Name,
    "a234567890123456789012345678901234567890123456789012345678901234"
)]
#[case::uppercase(r#"{"schema":"<version>","backend":"toOls"}"#, "backend", Rule::Name, "toOls")]
#[case::leading_digit(r#"{"schema":"<version>","backend":"9tools"}"#, "backend", Rule::Name, "9tools")]
#[case::trailing_hyphen(r#"{"schema":"<version>","backend":"tools-"}"#, "backend", Rule::Name, "tools-")]
#[case::hyphens_in_a_row(r#"{"schema":"<version>","backend":"xn--tools"}"#, "backend", Rule::Name, "xn--tools")]
#[case::underscore(r#"{"schema":"<version>","backend":"to_ols"}"#, "backend", Rule::Name, "to_ols")]
#[case::non_ascii(r#"{"schema":"<version>","backend":"töols"}"#, "backend", Rule::Name, "töols")]
#[case::another_release_with_the_same_prefix(r#"{"schema":"<version>.1","backend":"tools"}"#, "schema", Rule::Schema, "<version>.1")]
#[case::empty_release(r#"{"schema":"","backend":"tools"}"#, "schema", Rule::Schema, "")]
#[case::run_timeout_of_no_length(r#"{"schema":"<version>","backend":"tools","timeout":"0s"}"#, "timeout", Rule::Duration, "0s")]
#[case::run_timeout_of_a_month(r#"{"schema":"<version>","backend":"tools","timeout":"1mo"}"#, "timeout", Rule::Duration, "1mo")]
#[case::container_image_of_a_capital(
    r#"{"schema":"<version>","backend":"tools","local":{"containers":[{"id":"container:search","image":"Search:1"}]}}"#,
    "local.containers[0].image",
    Rule::Image,
    "Search:1"
)]
#[case::app_image_by_tag(
    r#"{"schema":"<version>","backend":"tools","apps":[{"id":"app:legacy","source":{"image":{"reference":"legacy:1.4"}}}]}"#,
    "apps[0].source.image.reference",
    Rule::Reference,
    "legacy:1.4"
)]
#[case::app_image_that_is_no_reference(
    r#"{"schema":"<version>","backend":"tools","apps":[{"id":"app:legacy","source":{"image":{"reference":"Legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}}]}"#,
    "apps[0].source.image.reference",
    Rule::Image,
    "Legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
)]
fn refused_value_prints_its_path_and_its_refusal(#[case] text: &str, #[case] path: &str, #[case] rule: Rule, #[case] found: &str) {
    let found = found.replace("<version>", env!("CARGO_PKG_VERSION"));
    let want = format!("{} at line ", Refusal::Value { rule, found });
    assert_refused_at(text, path, &want);
}

#[rstest]
#[case::unknown_key(r#"{"schema":"<version>","backend":"tools","extra":1}"#, "extra", "unknown field `extra`")]
#[case::missing_schema(r#"{"backend":"tools"}"#, ".", "missing field `schema`")]
#[case::missing_backend(r#"{"schema":"<version>"}"#, ".", "missing field `backend`")]
#[case::input_after_the_document(r#"{"schema":"<version>","backend":"tools"} 1"#, ".", "trailing characters")]
#[case::document_as_a_list(r#"["<version>","tools"]"#, ".", "invalid type: sequence")]
#[case::local_as_a_list(r#"{"schema":"<version>","backend":"tools","local":[null,[],[]]}"#, "local", "invalid type: sequence")]
#[case::network_word_as_a_record(r#"{"schema":"<version>","backend":"tools","network":{"tailscale.tailnet":null}}"#, "network.tailscale.tailnet", "invalid type: null")]
fn refused_document_names_the_path_and_cause(#[case] document: &str, #[case] path: &str, #[case] reason: &str) { assert_refused_at(document, path, reason); }

#[test]
fn semantic_refusal_keeps_the_declaration_and_reports_all_independent_causes() {
    let text = r#"{"schema":"<version>","backend":"tools",
        "local":{
            "containers":[
                {"id":"container:proxy","image":"proxy@sha256:0000000000000000000000000000000000000000000000000000000000000000"},
                {"id":"container:proxy","image":"proxy@sha256:1111111111111111111111111111111111111111111111111111111111111111"}],
            "daemons":[
                {"id":"daemon:sync","command":["sync"],"after":["daemon:vpn"]},
                {"id":"daemon:loop","command":["loop"],"after":["daemon:loop"]}]},
        "apps":[{"id":"app:portal","source":{"files":{"folder":"public"}}},{"id":"app:portal","source":{"files":{"folder":"manual"}}}],
        "environments":[{"id":"environment:production","machines":[{"id":"machine:edge","capacity":{"ssh":{"host":"10.0.0.7"}}}]}]}"#;
    let want_lines = [
        "`app:portal` is stated more than once, by the backend",
        "`container:proxy` is stated more than once, by `local`",
        "`daemon:loop` starts after itself, through `after`",
        "`daemon:sync` names `daemon:vpn`, which `local` does not hold",
    ];
    let outcome = decode(text);
    let got = match &outcome {
        Err(failure @ DocumentError::Rules { document, .. }) => {
            let printed = failure.to_string();
            let mut lines = printed.lines().map(str::to_owned).collect::<Vec<_>>();
            lines.sort_unstable();
            let retained = document.environments.iter().map(|environment| environment.id.to_string()).collect::<Vec<_>>();
            Some((lines, retained))
        }
        _ => None,
    };
    assert_eq!(got, Some((want_lines.map(str::to_owned).to_vec(), vec!["environment:production".to_owned()])), "{outcome:?}");
}
