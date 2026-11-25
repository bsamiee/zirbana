//! Documents: what `document` decodes into its model, and what it refuses by field.
//!
//! Every module of this crate reads a document's text through `golden` and `checked` here, and asserts what a check refuses through
//! `assert_refusals` and where a decode is refused through `assert_refused_at`.

use core::assert_matches;
use core::fmt::Debug;

use nonempty_collections::{NEVec, nebts};
use rstest::rstest;
use serde_path_to_error::Error;
use zirbana_document::{Document, DocumentError, Schema, decoded};
use zirbana_types::{By, Field, Id, Key, Kind, Name, Owner, Refusal, Restart, Rule, Subject, Supervisor};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A document's text with `<version>` written as the engine's, decoded.
pub(crate) fn golden(text: &str) -> Result<Document, DocumentError> { decoded(text.replace("<version>", VERSION).as_bytes()) }

/// A document's text decoded as `golden` decodes it, with the rules across fields it breaks held apart from the field its shape is refused at.
pub(crate) fn checked(text: &str) -> Result<Result<Document, NEVec<Refusal>>, Error<serde_json::Error>> {
    match golden(text) {
        Ok(document) => Ok(Ok(document)),
        Err(DocumentError::Rules(refusals)) => Ok(Err(refusals)),
        Err(DocumentError::Shape(source)) => Err(source),
    }
}

/// Asserts that a check of a document's text refuses each of `want` and nothing else, in any order, or passes where `want` is empty, `want` holding
/// no refusal twice.
#[track_caller]
pub(crate) fn assert_refusals<T>(text: &str, check: impl FnOnce(&str) -> Result<Result<T, NEVec<Refusal>>, Error<serde_json::Error>>, want: &[Refusal], context: &str)
where T: Debug {
    let got = &check(text);
    let refused = matches!(got, Ok(Err(refusals)) if refusals.len().get() == want.len() && want.iter().all(|refusal| refusals.contains(refusal)));
    assert!(refused || matches!(got, Ok(Ok(_)) if want.is_empty()), "{context}: {text}\n  got:  {got:?}\n  want: {want:?}");
}

/// Asserts that a decode of a document's text is refused at the field of this path, as `serde_path_to_error` writes it.
#[track_caller]
pub(crate) fn assert_refused_at<T>(text: &str, decode: impl FnOnce(&str) -> Result<T, DocumentError>, path: &str, context: &str)
where T: Debug {
    let decoded = &decode(text);
    assert_matches!(decoded, Err(DocumentError::Shape(error)) if error.path().to_string() == path, "{context}: {text}\n  got:  {decoded:?}\n  want: refused at {path}");
}

/// `name` of kind `kind`, as a refusal names it.
pub(crate) fn thing(kind: Kind, name: &str) -> Result<Subject, Refusal> { Name::try_new(name).map(|name| Subject::Thing { kind, name }) }

#[test]
fn smallest_document_decodes_to_its_release_and_backend_name() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document { schema: Schema, backend: Name::try_new("tools")?, .. };
    assert_eq!(golden("{\"schema\":\"<version>\",\"backend\":\"tools\"} \n\t")?, want, "the smallest document, JSON whitespace after it");
    Ok(())
}

#[rstest]
#[case::one_letter("a")]
#[case::digits_and_hyphen_inside("to-ols1")]
#[case::hyphens_apart_inside("a-b-c")]
#[case::sixty_three_characters("a23456789012345678901234567890123456789012345678901234567890123")]
fn name_within_the_rule_is_kept_unchanged(#[case] name: &str) -> Result<(), Refusal> {
    assert_eq!(Name::try_new(name)?.as_ref(), name, "a letter, then lowercase letters, digits, and inner hyphens, never two in a row, 63 characters at most");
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
// Decision 92: two hyphens in a row, anywhere, which a member refusing `--` would refuse at a later growth step, punycode's `xn--` among them.
#[case::hyphens_in_a_row_inside("a--b")]
#[case::three_hyphens_in_a_row("a---b")]
#[case::punycode_opening("xn--tools")]
fn name_outside_the_rule_is_refused_as_written(#[case] name: &str) {
    assert_eq!(Name::try_new(name).map(|_| ()), Err(Refusal::Value { rule: Rule::Name, found: name.to_owned() }), "name: {name:?}");
}

#[rstest]
#[case::another_release("9.9.9")]
#[case::prerelease_of_the_engine(&format!("{VERSION}-rc.1"))]
#[case::empty("")]
fn schema_of_another_release_is_refused_as_written(#[case] schema: &str) {
    assert_eq!(schema.parse::<Schema>(), Err(Refusal::Value { rule: Rule::Schema, found: schema.to_owned() }), "a release no engine of this version printed: {schema:?}");
}

/// `portfolio`'s key `key`, as a refusal names it.
fn key(key: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new(key)? })) }

/// `portfolio`'s variable `name`, as a refusal names it.
fn variable(name: &str) -> Result<Subject, Refusal> { Ok(Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: name.to_owned() }) }

#[rstest]
#[case::value_outside_the_name_rule(
    || Ok(Refusal::Value { rule: Rule::Name, found: "Tools".to_owned() }),
    "`Tools` is not a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, never two in a row, 63 characters at most"
)]
#[case::value_outside_an_identity_rule(
    || Ok(Refusal::Value { rule: Rule::Identity(Kind::App), found: "daemon:sync".to_owned() }),
    "`daemon:sync` is not an identity written `app:` and a name other than `pg`"
)]
#[case::value_of_another_schema(|| Ok(Refusal::Value { rule: Rule::Schema, found: "9.9.9".to_owned() }), format!("`9.9.9` is not the schema of this engine, `{VERSION}`"))]
#[case::repeated_in_local(
    || Ok(Refusal::Duplicate { subject: thing(Kind::Container, "search")?, by: nebts![Subject::Local] }),
    "`container:search` is stated more than once, by `local`"
)]
#[case::repeated_in_the_backend(
    || Ok(Refusal::Duplicate { subject: thing(Kind::App, "portfolio")?, by: nebts![Subject::Backend] }),
    "`app:portfolio` is stated more than once, by the backend"
)]
#[case::repeated_by_the_keys_that_yield_it(
    || Ok(Refusal::Duplicate { subject: variable("ZIRBANA_DB_URL")?, by: nebts![key("dbUrl")?, key("db")?] }),
    "`ZIRBANA_DB_URL` of `app:portfolio` is stated more than once, by `portfolio.db`, `portfolio.dbUrl`"
)]
#[case::unresolved_in_local(
    || Ok(Refusal::Unresolved { subject: thing(Kind::Daemon, "sync")?, names: thing(Kind::Daemon, "vpn")?, within: Box::new(Subject::Local) }),
    "`daemon:sync` names `daemon:vpn`, which `local` does not hold"
)]
#[case::unhonored_by_launchd(
    || Ok(Refusal::Unhonored { subject: thing(Kind::Daemon, "sync")?, field: Field::Signal, by: By::Supervisor(Supervisor::Launchd) }),
    "`daemon:sync` holds a `keep.stop.signal`, which launchd cannot honor"
)]
#[case::unhonored_by_docker(
    || Ok(Refusal::Unhonored { subject: thing(Kind::Container, "search")?, field: Field::Within, by: By::Supervisor(Supervisor::Docker) }),
    "`container:search` holds a `keep.ready.within`, which Docker cannot honor"
)]
#[case::unhonored_by_an_ephemeral_lifetime(
    || Ok(Refusal::Unhonored { subject: thing(Kind::Container, "scratch")?, field: Field::Restart(Restart::OnFailure), by: By::Ephemeral }),
    "`container:scratch` holds `on-failure` in `keep.restart`, where an ephemeral container restarts `never`"
)]
#[case::unhonored_by_a_secret(
    || Ok(Refusal::Unhonored { subject: variable("STRIPE_KEY")?, field: Field::Env(Key::try_new("stripeKey")?), by: By::Secret }),
    "`STRIPE_KEY` of `app:portfolio` holds `stripeKey` in `env`, which `settings` holds as a secret, never written in code nor baked into a build"
)]
#[case::unhonored_by_postgres(
    || Ok(Refusal::Unhonored { subject: key("db")?, field: Field::Extension("timescaledb".to_owned()), by: By::Postgres }),
    "`portfolio.db` holds `timescaledb` in `extensions`, which the member's image does not hold"
)]
#[case::unhonored_by_a_members_limit(
    || Ok(Refusal::Unhonored { subject: key("files")?, field: Field::Name, by: By::Limit(63) }),
    "`portfolio.files` holds a name, past 63 characters, the limit of its member"
)]
// Decision 447: a spelling one member of its category refuses, in a clause as every other word.
#[case::unhonored_by_a_members_spelling(
    || Ok(Refusal::Unhonored { subject: key("s3alias")?, field: Field::Name, by: By::Spelling }),
    "`portfolio.s3alias` holds a name, which its member refuses as a spelling"
)]
// decision 559: a named queue with no receiver, and a received queue with no home among several databases.
#[case::named_queue_no_app_receives(
    || Ok(Refusal::Unhonored { subject: Subject::Owner(Owner::Backend { name: Name::try_new("uploads")? }), field: Field::Name, by: By::Unreceived }),
    "`uploads` holds a name, which no app receives"
)]
#[case::received_queue_with_no_database_among_several(
    || Ok(Refusal::Unhonored { subject: key("inbox")?, field: Field::Database, by: By::Databases }),
    "`portfolio.inbox` holds a `database`, left out, where its app holds more than one PostgreSQL request"
)]
#[case::cycle(|| Ok(Refusal::Cycle { daemon: Id { name: Name::try_new("sync")? } }), "`daemon:sync` starts after itself, through `after`")]
fn each_relation_prints_its_subjects_in_one_sentence(#[case] refusal: fn() -> Result<Refusal, Refusal>, #[case] want: String) -> Result<(), Refusal> {
    assert_eq!(refusal()?.to_string(), want, "decision [387]: each relation names its subjects, and a value what it is not");
    Ok(())
}

/// Decisions 166 and 373: an empty list or map equals one left out wherever both mean none, at each field of each shape that holds one.
#[rstest]
#[case::of_the_backend(r#""apps":[],"environments":[],"local":{"containers":[],"daemons":[]}"#, r#""local":{}"#)]
#[case::of_an_app_and_an_environment(
    r#""local":{"containers":[{"id":"container:search","image":"<image>","env":{}}],"daemons":[{"id":"daemon:sync","command":["sync"],"env":{},"after":[]}]},
       "apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","cache":[],"env":{}}},"needs":{"db":{"postgres":{"extensions":[]}}},"settings":{},"processes":{}}],
       "environments":[{"id":"environment:production","machines":[],"forms":[],"members":[],"instances":[],"place":[],"routes":[],"settings":[],"containers":[],"daemons":[]}]"#,
    r#""local":{"containers":[{"id":"container:search","image":"<image>"}],"daemons":[{"id":"daemon:sync","command":["sync"]}]},
       "apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"needs":{"db":{"postgres":{}}}}],
       "environments":[{"id":"environment:production"}]"#
)]
fn empty_list_or_map_decodes_as_that_field_left_out(#[case] stated: &str, #[case] left_out: &str) -> Result<(), DocumentError> {
    let document = |fields: &str| golden(&format!(r#"{{"schema":"<version>","backend":"tools",{fields}}}"#));
    assert_eq!(document(stated)?, document(left_out)?, "stated: {stated}");
    Ok(())
}

#[rstest]
#[case::name(r#"{"backend":"Tools","schema":"<version>"}"#, "backend", Rule::Name, "Tools")]
#[case::reference(
    r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:legacy","source":{"image":{"reference":"legacy:1.4"}}}]}"#,
    "apps[0].source.image.reference",
    Rule::Reference,
    "legacy:1.4"
)]
fn refused_value_is_printed_as_its_path_and_its_refusal_alone(#[case] text: &str, #[case] path: &str, #[case] rule: Rule, #[case] found: &str) {
    let want = format!("{path}: {} at line ", Refusal::Value { rule, found: found.to_owned() });
    let printed = &golden(text);
    assert_matches!(printed, Err(error) if error.to_string().starts_with(&want), "the path, the refusal, then serde_json's place, nothing between: {printed:?}");
}

#[rstest]
#[case::unknown_key(r#"{"schema":"<version>","backend":"tools","extra":1}"#, "extra")]
#[case::refused_name(r#"{"schema":"<version>","backend":"Tools"}"#, "backend")]
#[case::refused_schema(r#"{"schema":"9.9.9","backend":"tools"}"#, "schema")]
#[case::missing_backend(r#"{"schema":"<version>"}"#, ".")]
#[case::input_after_the_document(r#"{"schema":"<version>","backend":"tools"} 1"#, ".")]
#[case::document_as_a_list(r#"["<version>","tools",null,null,[],[]]"#, ".")]
#[case::local_as_a_list(r#"{"schema":"<version>","backend":"tools","local":[null,[],[]]}"#, "local")]
fn refused_document_names_the_path_of_its_fault(#[case] document: &str, #[case] path: &str) { assert_refused_at(document, golden, path, "document"); }

#[test]
fn rules_broken_under_local_and_under_apps_are_reported_together() -> Result<(), Refusal> {
    let document = r#"{"schema":"<version>","backend":"tools",
        "local":{"containers":[{"id":"container:proxy","image":"<old>"},{"id":"container:proxy","image":"<new>"}]},
        "apps":[{"id":"app:portal","source":{"files":{"folder":"public"}}},{"id":"app:portal","source":{"files":{"folder":"manual"}}}]}"#;
    let want =
        [Refusal::Duplicate { subject: thing(Kind::Container, "proxy")?, by: nebts![Subject::Local] }, Refusal::Duplicate { subject: thing(Kind::App, "portal")?, by: nebts![Subject::Backend] }];
    assert_refusals(document, checked, &want, "each subject, in any order");
    Ok(())
}

#[test]
fn broken_rules_print_one_line_each() {
    let document = r#"{"schema":"<version>","backend":"tools",
        "local":{"daemons":[{"id":"daemon:sync","command":["sync"],"after":["daemon:net","daemon:vpn"]}]}}"#;
    let printed = golden(document).map_or_else(|error| error.to_string(), |_| String::new());
    let mut lines = printed.lines().collect::<Vec<_>>();
    lines.sort_unstable();
    let want = ["`daemon:sync` names `daemon:net`, which `local` does not hold", "`daemon:sync` names `daemon:vpn`, which `local` does not hold"];
    assert_eq!(lines, want, "each refusal once, a line each, in any order: {printed:?}");
}
