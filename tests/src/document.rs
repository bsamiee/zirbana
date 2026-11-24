//! Documents: what `document` decodes into its model, and what it refuses by field.
//!
//! Every module of this crate reads a document's text through `golden` and `checked` here, and asserts what a check refuses through
//! `assert_refusals` and where a decode is refused through `assert_refused_at`.

use core::fmt::Debug;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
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
    assert!(matches!(decoded, Err(DocumentError::Shape(error)) if error.path().to_string() == path), "{context}: {text}\n  got:  {decoded:?}\n  want: refused at {path}");
}

/// `name` of kind `kind`, as a refusal names it.
pub(crate) fn thing(kind: Kind, name: &str) -> Result<Subject, Refusal> { Name::try_new(name).map(|name| Subject::Thing { kind, name }) }

#[test]
fn smallest_document_decodes_to_its_release_and_backend_name() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document { schema: Schema, backend: Name::try_new("tools")?, account: None, local: None, apps: Vec::new(), environments: Vec::new() };
    assert_eq!(golden("{\"schema\":\"<version>\",\"backend\":\"tools\"} \n\t")?, want, "the smallest document, JSON whitespace after it");
    Ok(())
}

#[rstest]
#[case::one_letter("a")]
#[case::digits_and_hyphen_inside("to-ols1")]
#[case::hyphens_in_a_row_inside("a--b")]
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
    assert_eq!(VERSION.parse::<Schema>(), Ok(Schema), "the engine's own release");
    assert_eq!("9.9.9".parse::<Schema>(), Err(Refusal::Value { rule: Rule::Schema, found: "9.9.9".to_owned() }), "a release no engine of this version printed");
}

/// `portfolio`'s key `key`, as a refusal names it.
fn key(key: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new(key)? })) }

/// `portfolio`'s variable `name`, as a refusal names it.
fn variable(name: &str) -> Result<Subject, Refusal> { Ok(Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: name.to_owned() }) }

#[rstest]
#[case::value_outside_the_name_rule(
    || Ok(Refusal::Value { rule: Rule::Name, found: "Tools".to_owned() }),
    "`Tools` is not a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, 63 characters at most"
)]
#[case::value_outside_an_identity_rule(
    || Ok(Refusal::Value { rule: Rule::Identity(Kind::App), found: "daemon:sync".to_owned() }),
    "`daemon:sync` is not an identity written `app:` and a name"
)]
#[case::value_of_another_schema(|| Ok(Refusal::Value { rule: Rule::Schema, found: "9.9.9".to_owned() }), format!("`9.9.9` is not the schema of this engine, `{VERSION}`"))]
#[case::repeated_in_local(
    || Ok(Refusal::Duplicate { subject: thing(Kind::Container, "search")?, by: BTreeSet::from([Subject::Local]) }),
    "`container:search` is stated more than once, by `local`"
)]
#[case::repeated_in_the_backend(
    || Ok(Refusal::Duplicate { subject: thing(Kind::App, "portfolio")?, by: BTreeSet::from([Subject::Backend]) }),
    "`app:portfolio` is stated more than once, by the backend"
)]
#[case::repeated_by_the_keys_that_yield_it(
    || Ok(Refusal::Duplicate { subject: variable("ZIRBANA_DB_URL")?, by: BTreeSet::from([key("dbUrl")?, key("db")?]) }),
    "`ZIRBANA_DB_URL` of `app:portfolio` is stated more than once, by `portfolio.db`, `portfolio.dbUrl`"
)]
#[case::repeated_key_of_an_app(
    || Ok(Refusal::Duplicate { subject: key("db")?, by: BTreeSet::from([thing(Kind::App, "portfolio")?]) }),
    "`portfolio.db` is stated more than once, by `app:portfolio`"
)]
#[case::unresolved_in_local(
    || Ok(Refusal::Unresolved { subject: thing(Kind::Daemon, "sync")?, names: thing(Kind::Daemon, "vpn")?, within: Box::new(Subject::Local) }),
    "`daemon:sync` names `daemon:vpn`, which `local` does not hold"
)]
#[case::unresolved_in_an_app(
    || Ok(Refusal::Unresolved { subject: variable("API_URL")?, names: key("apiUrl")?, within: Box::new(thing(Kind::App, "portfolio")?) }),
    "`API_URL` of `app:portfolio` names `portfolio.apiUrl`, which `app:portfolio` does not hold"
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
    "`portfolio.db` holds `timescaledb` in `extensions`, which PostgreSQL cannot install"
)]
#[case::unhonored_by_a_members_limit(
    || Ok(Refusal::Unhonored { subject: Subject::Owner(Owner::Backend { name: Name::try_new("uploads")? }), field: Field::Name, by: By::Limit(47) }),
    "`uploads` holds a name, past 47 characters, the limit of its member"
)]
#[case::cycle(|| Ok(Refusal::Cycle { daemon: Id { name: Name::try_new("sync")? } }), "`daemon:sync` starts after itself, through `after`")]
fn each_relation_prints_its_subjects_in_one_sentence(#[case] refusal: fn() -> Result<Refusal, Refusal>, #[case] want: String) -> Result<(), Refusal> {
    assert_eq!(refusal()?.to_string(), want, "decision [387]: each relation names its subjects, and a value what it is not");
    Ok(())
}

#[test]
fn refused_name_is_printed_as_its_refusal_alone() {
    let want = "backend: `Tools` is not a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, 63 characters at most at line 1 column 18";
    let printed = &golden(r#"{"backend":"Tools","schema":"<version>"}"#);
    assert!(matches!(printed, Err(error) if error.to_string() == want), "the path, the refusal, and serde_json's place after the name's closing quote, nothing between: {printed:?}");
}

#[rstest]
#[case::unknown_key(r#"{"schema":"<version>","backend":"tools","extra":1}"#, "extra")]
#[case::refused_name(r#"{"schema":"<version>","backend":"Tools"}"#, "backend")]
#[case::refused_schema(r#"{"schema":"9.9.9","backend":"tools"}"#, "schema")]
#[case::prerelease_of_the_engine(r#"{"schema":"<version>-rc.1","backend":"tools"}"#, "schema")]
#[case::empty_schema(r#"{"schema":"","backend":"tools"}"#, "schema")]
#[case::missing_backend(r#"{"schema":"<version>"}"#, ".")]
#[case::missing_schema(r#"{"backend":"tools"}"#, ".")]
#[case::input_after_the_document(r#"{"schema":"<version>","backend":"tools"} 1"#, ".")]
#[case::document_as_a_list(r#"["<version>","tools",null,[]]"#, ".")]
#[case::local_as_a_list(r#"{"schema":"<version>","backend":"tools","local":[null,[],[]]}"#, "local")]
fn refused_document_names_the_path_of_its_fault(#[case] document: &str, #[case] path: &str) { assert_refused_at(document, golden, path, "document"); }

#[test]
fn rules_broken_under_local_and_under_apps_are_reported_together() -> Result<(), Refusal> {
    let document = r#"{"schema":"<version>","backend":"tools",
        "local":{"containers":[{"id":"container:proxy","image":"<old>"},{"id":"container:proxy","image":"<new>"}]},
        "apps":[{"id":"app:portal","source":{"files":{"folder":"public"}}},{"id":"app:portal","source":{"files":{"folder":"manual"}}}]}"#;
    let want = [
        Refusal::Duplicate { subject: thing(Kind::Container, "proxy")?, by: BTreeSet::from([Subject::Local]) },
        Refusal::Duplicate { subject: thing(Kind::App, "portal")?, by: BTreeSet::from([Subject::Backend]) },
    ];
    assert_refusals(document, checked, &want, "each subject, in any order");
    Ok(())
}
