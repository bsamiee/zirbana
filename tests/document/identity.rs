use core::assert_matches;
use core::num::NonZero;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rstest::rstest;
use zirbana_document::error::{Refusal, Rule};
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::{Folder, Key, Name, VariableName};
use zirbana_document::process::{Probe, Ready};

// --- [IDENTITIES] ----------------------------------------------------------------------

#[rstest]
#[case::environment_named_local(
    || Ok(Id::<{ Kind::Environment }>::try_from(Name::try_new("local")?)?.to_string()),
    Err(Refusal::Value { rule: Rule::Identity(Kind::Environment), found: "environment:local".to_owned() })
)]
#[case::app_named_pg(
    || Ok(Id::<{ Kind::App }>::try_from(Name::try_new("pg")?)?.to_string()),
    Err(Refusal::Value { rule: Rule::Identity(Kind::App), found: "app:pg".to_owned() })
)]
#[case::machine_named_local(|| Ok(Id::<{ Kind::Machine }>::try_from(Name::try_new("local")?)?.to_string()), Ok("machine:local"))]
#[case::environment_named_production(|| Ok(Id::<{ Kind::Environment }>::try_from(Name::try_new("production")?)?.to_string()), Ok("environment:production"))]
fn name_its_kind_reserves_builds_no_identity_of_that_kind(#[case] built: fn() -> Result<String, Refusal>, #[case] want: Result<&str, Refusal>) {
    let want = want.map(str::to_owned);
    assert_eq!(built(), want, "a name `local` or `pg` refused under the kind reserving it alone");
}

// --- [TEXT] ----------------------------------------------------------------------------

#[rstest]
#[case::one_word("db", "ZIRBANA_DB")]
#[case::camel_case_words("uploadQueue", "ZIRBANA_UPLOAD_QUEUE")]
fn key_names_its_variable_in_upper_snake_case_after_zirbana(#[case] key: &str, #[case] want: &str) -> Result<(), Refusal> {
    assert_eq!(VariableName::from(&Key::try_new(key)?).as_ref(), want, "key `{key}`");
    Ok(())
}

#[rstest]
#[case::both_written_from_their_current_folder("./apps/portfolio", "./sql", "apps/portfolio/sql")]
#[case::outer_folder_empty("", "sql/./schema", "sql/schema")]
fn folder_joined_to_another_holds_the_outer_parts_then_the_inner(#[case] outer: &str, #[case] inner: &str, #[case] want: &str) -> Result<(), Refusal> {
    let joined = Folder::try_from(PathBuf::from(outer))?.join(&Folder::try_from(PathBuf::from(inner))?);
    assert_eq!(joined.as_os_str(), OsStr::new(want), "`{inner}` inside `{outer}`");
    Ok(())
}

#[test]
fn folder_that_is_no_utf8_is_refused_by_the_folder_rule() {
    let path = Path::new(OsStr::from_bytes(b"apps/\xFF"));
    let want = Refusal::Value { rule: Rule::Folder, found: path.display().to_string() };
    assert_eq!(Folder::try_from(path.to_path_buf()), Err(want), "a folder whose name holds the byte 0xFF");
}

#[test]
fn resolved_http_probe_preserves_the_endpoint_and_requires_its_port() -> Result<(), Box<dyn core::error::Error>> {
    let text = r#"{"http":":9100/health?source=ready"}"#;
    let declared = text.parse::<Ready<NonZero<u16>>>()?;
    let probe = match &declared {
        Ready::Probe { probe: Probe::Http(endpoint), within } => Some((endpoint.port.get(), endpoint.path.as_ref(), endpoint.to_string(), core::time::Duration::from(*within))),
        _ => None,
    };
    assert_eq!(probe, Some((9100, "/health?source=ready", ":9100/health?source=ready".to_owned(), core::time::Duration::from_secs(60))));
    let refused = Refusal::Value { rule: Rule::HttpPort, found: "/health".to_owned() }.to_string();
    let got = r#"{"http":"/health"}"#.parse::<Ready<NonZero<u16>>>();
    assert_matches!(&got, Err(error) if error.path().to_string() == "http" && error.inner().to_string().starts_with(&refused), "a resolved probe stating no port: {got:?}");
    Ok(())
}
