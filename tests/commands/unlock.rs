use std::io;

use rstest::rstest;
use sysexits::ExitCode;
use tempfile::TempDir;

use super::{Process, Project, engine};

#[rstest]
#[case::invalid_scope("container/web", "`container/web` is not a unit of stored state")]
#[case::named_account("account/main", "`account/main` is not a unit of stored state")]
#[case::absent_machine_name("machine", "`machine` is not a unit of stored state")]
fn unlock_refuses_invalid_units_before_loading_a_definition(#[case] unit: &str, #[case] cause: &str) -> io::Result<()> {
    let empty = TempDir::new_in("/tmp")?;
    fs_err::write(empty.path().join("backend.ts"), "throw new Error('unlock evaluated the declaration');")?;
    let output = Process::captured(engine(empty.path()).args(["state", "unlock", unit]))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "{unit}: {stderr}");
    assert!(stderr.contains(cause) && !stderr.contains("unlock evaluated the declaration"), "{unit}: {stderr}");
    Ok(())
}

#[rstest]
#[case::account("account")]
#[case::machine("machine/web")]
#[case::environment("environment/production")]
#[case::app("app/portfolio")]
fn unlock_recognizes_each_unit_and_names_the_backend_without_a_bucket(#[case] unit: &str) -> io::Result<()> {
    let root = Project::new(r#"export default { schema: "<version>", backend: "tools" };"#)?;
    let output = Process::captured(root.command().args(["state", "unlock", unit]))?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()),
        (Ok(ExitCode::Usage), b"".as_slice(), b"error: backend `tools` has no remote state bucket\n".as_slice()),
        "{unit} reaches state selection"
    );
    Ok(())
}

#[test]
fn unlock_names_the_missing_configuration_for_the_declared_store() -> io::Result<()> {
    let state = r#""s3.compatible": { bucket: "deployment-journal", endpoint: "https://storage.example", region: "us-east-1" }"#;
    let root = Project::new(&format!(r#"export default {{ schema: "<version>", backend: "tools", state: {{ {state} }} }};"#))?;
    let output = Process::captured(root.command().args(["state", "unlock", "environment/production"]).env_remove("S3_ACCESS_KEY_ID"))?;
    let cause = "error: deployment-journal needs credential `S3_ACCESS_KEY_ID` with `S3_SECRET_ACCESS_KEY`\n";
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()), (Ok(ExitCode::Config), b"".as_slice(), cause.as_bytes()));
    Ok(())
}
