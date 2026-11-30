use core::assert_matches;
use core::fmt::Debug;

use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::json;
use serde_path_to_error::Error;
use zirbana_document::{Daemon, Document, DocumentError, Kind, Name, Refusal, Rule, Schema, Subject, WorkingDirectory, decoded};

pub(crate) fn decode(text: &str) -> Result<Document, DocumentError> { decoded(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes()) }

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
        refusals.sort_by_cached_key(ToString::to_string);
        refusals
    };
    let got = check(text).map(|checked| checked.map_or_else(|refusals| ordered(refusals.into()), |_| Vec::new()));
    let want = ordered(want.to_vec());
    assert_matches!(got, Ok(refused) if refused == want, "{context}: {text}\n  want: {want:?}");
}

#[track_caller]
pub(crate) fn assert_refused_at<T>(text: &str, decoder: impl FnOnce(&str) -> Result<T, DocumentError>, path: &str, context: &str)
where T: Debug {
    let got = &decoder(text);
    assert_matches!(got, Err(DocumentError::Shape(error)) if error.path().to_string() == path, "{context}: {text}\n  got:  {got:?}\n  want: refused at {path}");
}

pub(crate) fn directory(path: &str) -> Result<Option<WorkingDirectory>, Error<serde_json::Error>> {
    serde_path_to_error::deserialize(json!({ "id": "daemon:cwd", "command": ["cwd"], "cwd": path })).map(|daemon: Daemon| daemon.cwd)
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
#[case::another_release(r#"{"schema":"9.9.9","backend":"tools"}"#, "schema", Rule::Schema, "9.9.9")]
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
    let want = format!("{path}: {} at line ", Refusal::Value { rule, found: found.to_owned() });
    let got = &decode(text);
    assert_matches!(got, Err(error @ DocumentError::Shape(_)) if error.to_string().starts_with(&want), "{text}\n  got: {got:?}\n  want: {want}");
}

#[rstest]
#[case::unknown_key(r#"{"schema":"<version>","backend":"tools","extra":1}"#, "extra")]
#[case::missing_schema(r#"{"backend":"tools"}"#, ".")]
#[case::missing_backend(r#"{"schema":"<version>"}"#, ".")]
#[case::input_after_the_document(r#"{"schema":"<version>","backend":"tools"} 1"#, ".")]
#[case::document_as_a_list(r#"["<version>","tools"]"#, ".")]
#[case::local_as_a_list(r#"{"schema":"<version>","backend":"tools","local":[null,[],[]]}"#, "local")]
#[case::network_word_as_a_record(r#"{"schema":"<version>","backend":"tools","network":{"tailscale.tailnet":null}}"#, "network.tailscale.tailnet")]
fn refused_document_names_the_path_of_its_fault(#[case] document: &str, #[case] path: &str) { assert_refused_at(document, decode, path, "document"); }

#[test]
fn check_prints_every_refusal_of_one_pass_once_a_line_each() {
    let document = r#"{"schema":"<version>","backend":"tools",
        "local":{
            "containers":[
                {"id":"container:proxy","image":"proxy@sha256:0000000000000000000000000000000000000000000000000000000000000000"},
                {"id":"container:proxy","image":"proxy@sha256:1111111111111111111111111111111111111111111111111111111111111111"}],
            "daemons":[
                {"id":"daemon:sync","command":["sync"],"after":["daemon:vpn"]},
                {"id":"daemon:loop","command":["loop"],"after":["daemon:loop"]}]},
        "apps":[{"id":"app:portal","source":{"files":{"folder":"public"}}},{"id":"app:portal","source":{"files":{"folder":"manual"}}}],
        "environments":[{"id":"environment:production","machines":[{"id":"machine:edge","capacity":{"ssh":{"host":"10.0.0.7"}}}]}]}"#;
    let printed = decode(document).err().map(|refused| {
        let mut lines = refused.to_string().lines().map(str::to_owned).collect::<Vec<_>>();
        lines.sort_unstable();
        lines
    });
    let want = [
        "`app:portal` is stated more than once, by the backend",
        "`container:proxy` is stated more than once, by `local`",
        "`daemon:loop` starts after itself, through `after`",
        "`daemon:sync` names `daemon:vpn`, which `local` does not hold",
        "`environment:production` holds `machines`, with no `network` of the backend to join them",
        "`environment:production` holds `machines`, with no object storage form in the backend's `forms` to hold its state",
    ];
    assert_eq!(printed, Some(want.map(str::to_owned).to_vec()), "refusals of `local`, `apps`, and `environments`, in any order");
}
