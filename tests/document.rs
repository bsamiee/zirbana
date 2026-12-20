mod apps;
mod catalog;
mod environments;
mod identity;
mod keep;
mod local;
mod vendors;

use core::assert_matches;
use std::path::Path;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rstest::rstest;
use serde_json::{Value, json};
use serde_path_to_error::Error;
use zirbana_document::definition::{Document, Project, Schema};
use zirbana_document::definition::DocumentError;
use zirbana_document::error::{Refusal, Rule, Subject};
use zirbana_document::identity::Kind;
use zirbana_document::names::Name;
use zirbana_document::source::Sites;

fn project(text: &str) -> Result<Project, DocumentError> { Project::from_json(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes()) }

pub(crate) fn decode(text: &str) -> Result<Document, DocumentError> { project(text).map(Project::into_document) }

pub(crate) fn checked(text: &str) -> Result<Result<Document, NEVec<Refusal>>, Error<serde_json::Error>> {
    match decode(text) {
        Ok(document) => Ok(Ok(document)),
        Err(DocumentError::Rules { diagnostics, .. }) => Ok(Err(diagnostics.into_nonempty_iter().map(|diagnostic| diagnostic.refusal).collect())),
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
    let outcome = decode(text);
    assert_matches!(
        &outcome, Err(DocumentError::Shape(error)) if error.path().to_string() == path && error.inner().to_string().starts_with(reason),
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

#[test]
fn missing_delivery_targets_and_shared_storage_retain_their_related_sites() -> Result<(), Box<dyn core::error::Error>> {
    let text = r#"{
        "schema":"<version>", "backend":"studio",
        "state":{"s3.compatible":{"bucket":"shared","endpoint":"https://storage.example.com","region":"west","credential":"STATE"}},
        "environments":[{"id":"environment:archive","backup":{"s3.compatible":{"bucket":"shared","endpoint":"https://storage.example.com/","region":"west","credential":"ARCHIVE"}}}],
        "delivery":{"github.delivery":{"production":"environment:missing","preview":{"environment":"environment:missing","lifetime":"PT24H"}}}
    }"#;
    let Err(DocumentError::Rules { diagnostics, .. }) = project(text) else { return Err("expected delivery and storage refusals".into()) };
    let sites = Sites::read(br#"[
        [[],"backend.ts",1],
        [["state"],"backend.ts",2],
        [["environments",0,"backup"],"backend.ts",3],
        [["delivery","github.delivery","production"],"backend.ts",4],
        [["delivery","github.delivery","preview","environment"],"backend.ts",5]
    ]"#)?;
    let found = diagnostics.into_nonempty_iter().map(|diagnostic| sites.locate(diagnostic)).map(|located| {
        (located.site.map(|site| site.1.get()), located.related.iter().map(|site| site.1.get()).collect::<Vec<_>>())
    }).collect::<Vec<_>>();
    assert_eq!(found, [(Some(3), vec![2]), (Some(4), vec![5])]);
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
#[case::another_release(r#"{"schema":"999.1.3","backend":"tools"}"#, "schema", Rule::Schema, "999.1.3")]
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
fn schema_preserves_app_local_references_for_declaration_hosts() {
    let schema = Document::schema();
    let shape = schema.as_value();
    let need = json!({"key":{"field":"needs","tag":"postgres"}});
    let roles = [
        ("/properties/schema/x-zirbana", json!({"fill":"version"})),
        ("/$defs/App/properties/processes/x-zirbana", json!({"attach":"ProcessReference"})),
        ("/$defs/SeedTarget/properties/database/x-zirbana", need.clone()),
        ("/$defs/Stream/properties/from/x-zirbana", need),
    ];
    assert_eq!(roles.iter().map(|(path, _)| (path, shape.pointer(path))).collect::<Vec<_>>(), roles.iter().map(|(path, role)| (path, Some(role))).collect::<Vec<_>>());
    let required = shape.pointer("/$defs/ProcessReference/required").and_then(Value::as_array).map(|fields| {
        let mut names = fields.iter().map(Value::as_str).collect::<Vec<_>>();
        names.sort_unstable();
        names
    });
    assert_eq!(required, Some(vec![Some("app"), Some("process")]));
    assert_eq!(shape.pointer("/$defs/ProcessReference/additionalProperties"), Some(&json!(false)));
}

#[test]
fn semantic_refusal_keeps_the_declaration_and_locates_independent_causes() -> Result<(), Box<dyn core::error::Error>> {
    let text = r#"{"schema":"<version>","backend":"tools",
        "local":{
            "containers":[
                {"id":"container:proxy","image":"proxy@sha256:0000000000000000000000000000000000000000000000000000000000000000"},
                {"id":"container:proxy","image":"proxy@sha256:1111111111111111111111111111111111111111111111111111111111111111"}],
            "daemons":[
                {"id":"daemon:sync","command":["sync"],"after":["daemon:vpn"]},
                {"id":"daemon:loop","command":["loop"],"after":["daemon:loop"]}]},
        "apps":[{"id":"app:portal","source":{"files":{"folder":"public"}}},{"id":"app:portal","source":{"files":{"folder":"manual"}}},
                {"id":"app:reader","source":{"node":{"folder":"reader"}},"needs":{"portal":{"app":"app:portal","process":"worker"}}}],
        "environments":[{"id":"environment:production","apps":["app:portal","app:reader"],"machines":[{"id":"machine:edge","capacity":{"ssh":{"host":"10.0.0.7"}}}]}]}"#;
    let outcome = Document::decode(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes())?.compile();
    let printed = outcome.as_ref().err().ok_or("Compilation accepted the refused declaration")?.to_string();
    let (document, diagnostics) = match outcome {
        Err(DocumentError::Rules { document, diagnostics }) => Some((document, diagnostics)),
        _ => None,
    }
    .ok_or("Expected a decoded document and semantic diagnostics")?;
    let sites = Sites::read(
        br#"[
        [[],"backend.ts",1],
        [["apps",0],"public.ts",29], [["apps",1],"manual.ts",17],
        [["apps",0,"id"],"public.ts",30], [["apps",1,"id"],"manual.ts",18],
        [["local","containers",0],"local.ts",4], [["local","containers",1],"local.ts",13],
        [["local","daemons",0],"unrelated.ts",8], [["local","daemons",0],"unrelated.ts",9],
        [["local","daemons"],"local.ts",31], [["local","daemons",1,"after"],"local.ts",52]
    ]"#,
    )?;
    let located = diagnostics.into_nonempty_iter().map(|diagnostic| sites.locate(diagnostic)).collect::<NEVec<_>>();
    let site = |site: &zirbana_document::source::Site| (site.0.as_path().to_owned(), site.1.get());
    let mut got = located.iter().map(|diagnostic| (diagnostic.refusal.to_string(), diagnostic.site.as_ref().map(site), diagnostic.related.iter().map(site).collect::<Vec<_>>())).collect::<Vec<_>>();
    got.sort_unstable();
    let at = |file, line| Some((Path::new(file).to_owned(), line));
    let want = [
        ("`app:portal` is stated more than once, by the backend", at("manual.ts", 17), vec![(Path::new("public.ts").to_owned(), 29)]),
        ("`container:proxy` is stated more than once, by `local`", at("local.ts", 13), vec![(Path::new("local.ts").to_owned(), 4)]),
        ("`daemon:loop` starts after itself, through `after`", at("local.ts", 52), vec![]),
        ("`daemon:sync` names `daemon:vpn`, which `local` does not hold", at("local.ts", 31), vec![]),
    ];
    let mut lines = printed.lines().collect::<Vec<_>>();
    lines.sort_unstable();
    assert_eq!(lines, want.each_ref().map(|(message, ..)| *message));
    assert_eq!(got, want.map(|(message, primary, related)| (message.to_owned(), primary, related)));
    let environment = document.environment(&Name::try_new("production")?).ok_or("production was lost")?;
    assert_eq!(environment.machines.iter().map(|machine| machine.id.name().as_ref()).collect::<Vec<_>>(), ["edge"]);
    Ok(())
}
