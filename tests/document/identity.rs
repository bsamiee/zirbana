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
#[case::machine_named_pg(|| Ok(Id::<{ Kind::Machine }>::try_from(Name::try_new("pg")?)?.to_string()), Ok("machine:pg"))]
#[case::environment_named_production(|| Ok(Id::<{ Kind::Environment }>::try_from(Name::try_new("production")?)?.to_string()), Ok("environment:production"))]
fn logical_name_reservations_belong_to_their_kind(#[case] built: fn() -> Result<String, Refusal>, #[case] want: Result<&str, Refusal>) {
    let want = want.map(str::to_owned);
    assert_eq!(built(), want, "a name `local` or `pg` refused under the kind reserving it alone");
}

// --- [TEXT] ----------------------------------------------------------------------------

#[rstest]
#[case::camel_case_words("uploadQueue", "ZIRBANA_UPLOAD_QUEUE")]
#[case::acronym_boundary("apiURL", "ZIRBANA_API_URL")]
fn request_key_maps_to_its_public_environment_variable(#[case] key: &str, #[case] want: &str) -> Result<(), Refusal> {
    assert_eq!(VariableName::from(&Key::try_new(key)?).as_ref(), want, "key `{key}`");
    Ok(())
}

#[rstest]
#[case::both_written_from_their_current_folder("./apps/portfolio", "./sql", "apps/portfolio/sql")]
#[case::outer_folder_empty("", "sql/./schema", "sql/schema")]
#[case::inner_folder_empty("./apps/docs", "", "apps/docs")]
fn relative_build_folders_preserve_which_path_owns_the_other(#[case] outer: &str, #[case] inner: &str, #[case] want: &str) -> Result<(), Refusal> {
    let joined = Folder::try_from(PathBuf::from(outer))?.join(&Folder::try_from(PathBuf::from(inner))?);
    assert_eq!(joined.as_os_str(), OsStr::new(want), "`{inner}` inside `{outer}`");
    Ok(())
}

#[test]
fn folder_that_is_no_utf8_is_refused_by_the_folder_rule() {
    let path = Path::new(OsStr::from_bytes(b"apps/\xFF"));
    let want = Refusal::Value { rule: Rule::Folder, found: "apps/�".to_owned() };
    assert_eq!(Folder::try_from(path.to_path_buf()), Err(want), "a folder whose name holds the byte 0xFF");
}

#[test]
fn resolved_http_probe_preserves_the_request_target_and_requires_a_port() -> Result<(), Box<dyn core::error::Error>> {
    let text = r#"{"http":":9100/health%2Fready?source=ready&full=0","within":"PT2.5S"}"#;
    let declared = text.parse::<Ready<NonZero<u16>>>()?;
    let probe = match &declared {
        Ready::Probe { probe: Probe::Http(endpoint), within } => Some((endpoint.port.get(), endpoint.path.as_ref(), core::time::Duration::from(*within))),
        _ => None,
    };
    assert_eq!(probe, Some((9100, "/health%2Fready?source=ready&full=0", core::time::Duration::from_millis(2500))));
    let refused = "`/health` is not where a resolved HTTP probe asks: `:<port>`, then a path from `/`";
    let got = r#"{"http":"/health"}"#.parse::<Ready<NonZero<u16>>>();
    assert_matches!(&got, Err(error) if error.path().to_string() == "http" && error.inner().to_string().starts_with(refused), "a resolved probe stating no port: {got:?}");
    Ok(())
}
