#![feature(default_field_values)]

mod apps;
mod environments;
mod identity;
mod local;
mod providers;

use core::assert_matches;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::diagnostics::{SourceMap, SourcePosition};
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError, Version};
use zirbana_project_tests::{decode, project};

#[track_caller]
fn assert_refused_at(text: &str, path: &str, reason: &str) {
    let outcome = decode(text);
    assert_matches!(
        &outcome, Err(DocumentError::Shape(error)) if error.path().to_string() == path && error.inner().to_string().starts_with(reason),
        "{text}\nExpected {path}: {reason}"
    );
}

#[rstest]
#[case::bare_with_whitespace_after_it("{\"schema\":\"<version>\",\"backend\":\"tools\"} \n\t")]
#[case::every_list_empty_and_local_empty(r#"{"schema":"<version>","backend":"tools","hosted":[],"local":{},"apps":[],"environments":[]}"#)]
fn smallest_document_decodes_to_its_release_and_backend_name(#[case] text: &str) -> Result<(), Box<dyn core::error::Error>> {
    let want = Document { schema: Version, backend: Name::try_new("tools")?, .. };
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
    let Err(DocumentError::Rules { document, refusals }) = project(text) else { return Err("expected delivery and storage refusals".into()) };
    let sites = SourceMap::read(
        br#"[
        [[],"backend.ts",1],
        [["state"],"backend.ts",2],
        [["environments",0,"backup"],"backend.ts",3],
        [["delivery","github.delivery","production"],"backend.ts",4],
        [["delivery","github.delivery","preview","environment"],"backend.ts",5]
    ]"#,
    )?;
    let line = |site: &SourcePosition| site.1.get();
    let located = sites.locate(&document, None, refusals);
    let found = located.iter().map(|found| (found.position.as_ref().map(line), found.related.iter().map(line).collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!(found, [(Some(3), vec![2]), (Some(4), vec![]), (Some(5), vec![])]);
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
#[case::empty_name(r#"{"schema":"<version>","backend":""}"#, "backend", "")]
#[case::sixty_four_characters(
    r#"{"schema":"<version>","backend":"a234567890123456789012345678901234567890123456789012345678901234"}"#,
    "backend",
    "a234567890123456789012345678901234567890123456789012345678901234"
)]
#[case::uppercase(r#"{"schema":"<version>","backend":"toOls"}"#, "backend", "toOls")]
#[case::leading_digit(r#"{"schema":"<version>","backend":"9tools"}"#, "backend", "9tools")]
#[case::trailing_hyphen(r#"{"schema":"<version>","backend":"tools-"}"#, "backend", "tools-")]
#[case::hyphens_in_a_row(r#"{"schema":"<version>","backend":"xn--tools"}"#, "backend", "xn--tools")]
#[case::underscore(r#"{"schema":"<version>","backend":"to_ols"}"#, "backend", "to_ols")]
#[case::non_ascii(r#"{"schema":"<version>","backend":"töols"}"#, "backend", "töols")]
#[case::another_release_with_the_same_prefix(r#"{"schema":"<version>.1","backend":"tools"}"#, "schema", "<version>.1")]
#[case::another_release(r#"{"schema":"999.1.3","backend":"tools"}"#, "schema", "999.1.3")]
#[case::empty_release(r#"{"schema":"","backend":"tools"}"#, "schema", "")]
#[case::run_timeout_of_no_length(r#"{"schema":"<version>","backend":"tools","timeout":"0s"}"#, "timeout", "0s")]
#[case::run_timeout_of_a_month(r#"{"schema":"<version>","backend":"tools","timeout":"1mo"}"#, "timeout", "1mo")]
#[case::container_image_of_a_capital(r#"{"schema":"<version>","backend":"tools","local":{"containers":[{"id":"container:search","image":"Search:1"}]}}"#, "local.containers[0].image", "Search:1")]
#[case::app_image_by_tag(r#"{"schema":"<version>","backend":"tools","apps":[{"id":"app:legacy","source":{"image":{"reference":"legacy:1.4"}}}]}"#, "apps[0].source.image.reference", "legacy:1.4")]
#[case::app_image_that_is_no_reference(
    r#"{"schema":"<version>","backend":"tools","apps":[{"id":"app:legacy","source":{"image":{"reference":"Legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}}]}"#,
    "apps[0].source.image.reference",
    "Legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
)]
fn refused_value_prints_its_path_and_its_refusal(#[case] text: &str, #[case] path: &str, #[case] found: &str) {
    let found = found.replace("<version>", env!("CARGO_PKG_VERSION"));
    assert_refused_at(text, path, &format!("`{found}` is not "));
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
    let binding = json!({"key":{"field":"resources","tag":"postgres"}});
    let roles = [
        ("/properties/schema/x-builder", json!("version")),
        ("/$defs/App/properties/processes/x-builder", json!({"attach":{"reference":"ProcessReference","implied":"web"}})),
        ("/$defs/Once/oneOf/1/oneOf/0/properties/seed/properties/database/x-builder", binding.clone()),
        ("/$defs/Stream/properties/from/x-builder", binding),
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
                {"id":"app:reader","source":{"node":{"folder":"reader"}},"resources":{"portal":{"app":"app:portal","process":"worker"}}}],
        "environments":[{"id":"environment:production","apps":["app:portal","app:reader"],"machines":[{"id":"machine:edge","capacity":{"ssh":{"host":"10.0.0.7"}}}]}]}"#;
    let outcome = Document::decode(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes())?.compile();
    let Err(DocumentError::Rules { document, refusals }) = outcome else { return Err("the refused declaration compiled".into()) };
    let sites = SourceMap::read(
        br#"[
        [[],"backend.ts",1],
        [["apps",0],"public.ts",29], [["apps",1],"manual.ts",17],
        [["apps",0,"id"],"public.ts",30], [["apps",1,"id"],"manual.ts",18],
        [["local","containers",0],"local.ts",4], [["local","containers",1],"local.ts",13],
        [["local","daemons",0],"unrelated.ts",8], [["local","daemons",0],"unrelated.ts",9],
        [["local","daemons"],"local.ts",31], [["local","daemons",1,"after"],"local.ts",52]
    ]"#,
    )?;
    let site = |site: &SourcePosition| (site.0.display().to_string(), site.1.get());
    let located = sites.locate(&document, None, refusals);
    let mut got = located.iter().map(|found| (found.position.as_ref().map(site), found.related.iter().map(site).collect::<Vec<_>>())).collect::<Vec<_>>();
    got.sort_unstable();
    let at = |file: &str, line| (file.to_owned(), line);
    let want = [(Some(at("local.ts", 13)), vec![at("local.ts", 4)]), (Some(at("local.ts", 31)), vec![]), (Some(at("local.ts", 52)), vec![]), (Some(at("manual.ts", 17)), vec![at("public.ts", 29)])];
    assert_eq!(got, want);
    let environment = document.environment(&Name::try_new("production")?).ok_or("production was lost")?;
    assert_eq!(environment.machines.iter().map(|machine| machine.id.name().as_ref()).collect::<Vec<_>>(), ["edge"]);
    Ok(())
}
