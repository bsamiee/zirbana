use std::io;
use std::process::{Command, Stdio};

use rstest::rstest;
use sysexits::ExitCode;
use sysexits::error::TryFromExitStatusError;
use tempfile::TempDir;

// --- [CONSTANTS] -----------------------------------------------------------------------

const BUCKETED: &str = concat!(
    r#"export default { schema: "<version>", backend: "tools", state: { "cloudflare.r2": { bucket: "private-state" } }, "#,
    r#"environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }] }] };"#,
);
const COMPATIBLE: &str = r#"export default { schema: "<version>", backend: "tools",
    state: { "s3.compatible": { bucket: "private-state", endpoint: "https://storage.example", region: "us-east-1" } } };"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn unlocked(definition: &str, unit: &str) -> io::Result<(Result<ExitCode, TryFromExitStatusError>, String, String)> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, TempDir::new()?);
    fs_err::write(root.path().join("backend.ts"), definition.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana"))
        .args(["unlock", unit])
        .current_dir(&root)
        .env("HOME", home.path())
        .env_remove("ZIRBANA_LOG")
        .env_remove("R2_ENDPOINT")
        .env_remove("S3_ACCESS_KEY_ID")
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
    const REFUSAL: &str = "error: backend `tools` has no remote state bucket\n";
    assert_eq!(unlocked(FILED, unit)?, (Ok(ExitCode::Usage), REFUSAL.to_owned(), String::new()), "{unit}: refused before any token is read");
    Ok(())
}

#[rstest]
#[case::r2(BUCKETED, "R2_ENDPOINT")]
#[case::compatible(COMPATIBLE, "S3_ACCESS_KEY_ID")]
fn the_state_provider_reports_its_own_missing_configuration(#[case] definition: &str, #[case] variable: &str) -> io::Result<()> {
    let refused = unlocked(definition, "environment/production")?;
    let said = format!("error: `{variable}` is unset for state bucket `private-state`\n");
    assert_eq!(refused, (Ok(ExitCode::Config), said, String::new()), "{variable}");
    Ok(())
}
