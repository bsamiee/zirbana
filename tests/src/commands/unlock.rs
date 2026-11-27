use std::io;
use std::process::{Command, Stdio};

use rstest::rstest;
use sysexits::ExitCode;
use sysexits::error::TryFromExitStatusError;
use tempfile::TempDir;

// --- [CONSTANTS] -----------------------------------------------------------------------

const BUCKETED: &str = concat!(
    r#"export default { schema: "<version>", backend: "tools", network: "tailscale.tailnet", forms: ["cloudflare.r2"], "#,
    r#"environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }] }] };"#,
);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn unlocked(definition: &str, unit: &str) -> io::Result<(Result<ExitCode, TryFromExitStatusError>, String, String)> {
    let (root, home) = (TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?, TempDir::new()?);
    fs_err::write(root.path().join("backend.ts"), definition.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    let output = Command::new(env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana"))
        .args(["unlock", unit])
        .current_dir(root.path())
        .env("HOME", home.path())
        .env_remove("ZIRBANA_LOG")
        .env_remove(zirbana_providers::cloudflare::TOKEN)
        .stdin(Stdio::null())
        .output()?;
    let (stderr, stdout) = (String::from_utf8_lossy(&output.stderr).into_owned(), String::from_utf8_lossy(&output.stdout).into_owned());
    Ok((ExitCode::try_from(output.status), stderr, stdout))
}

// --- [REFUSALS]

#[rstest]
#[case::a_kind_that_holds_no_state("container/web", "`container/web` is not a unit of stored state")]
#[case::the_account_under_a_name("account/main", "`account/main` is not a unit of stored state")]
#[case::a_kind_without_its_name("machine", "`machine` is not a unit of stored state")]
#[case::a_name_the_engine_refuses("machine/Web", "`Web` is not a name")]
fn a_unit_the_parser_refuses_exits_usage_naming_the_refused_text(#[case] unit: &str, #[case] refusal: &str) -> io::Result<()> {
    let (status, stderr, stdout) = unlocked(BUCKETED, unit)?;
    assert_eq!((status, stderr.contains(refusal), stdout), (Ok(ExitCode::Usage), true, String::new()), "{unit}: {stderr}");
    Ok(())
}

#[rstest]
#[case::the_account("account")]
#[case::a_machine("machine/web")]
#[case::an_environment("environment/production")]
#[case::an_app("app/portfolio")]
fn each_unit_of_a_backend_with_state_in_files_passes_the_parser_and_is_refused_as_usage_naming_the_backend(#[case] unit: &str) -> io::Result<()> {
    const FILED: &str = r#"export default { schema: "<version>", backend: "tools" };"#;
    const REFUSAL: &str = "error: backend `tools` keeps its stored state in files under this home, which hold no lock of a unit, \
        since a bucket holds it only where `forms` hold `cloudflare.r2` and an environment holds machines\n";
    assert_eq!(unlocked(FILED, unit)?, (Ok(ExitCode::Usage), REFUSAL.to_owned(), String::new()), "{unit}: refused before any token is read");
    Ok(())
}

#[test]
fn a_backend_whose_state_sits_in_a_bucket_is_refused_as_configuration_without_the_token_that_reaches_it() -> io::Result<()> {
    const REFUSAL: &str = "error: `CLOUDFLARE_API_TOKEN` is unset, where it reaches `tools-state`, the bucket of the backend's stored state\n";
    let refused = unlocked(BUCKETED, "environment/production")?;
    assert_eq!(refused, (Ok(ExitCode::Config), REFUSAL.to_owned(), String::new()), "the token is read from the invoking environment alone");
    Ok(())
}
