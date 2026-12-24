use std::io;

use sysexits::ExitCode;
use tempfile::TempDir;

use super::{Process, Project, engine};

#[test]
fn unlock_refuses_an_invalid_name_before_loading_a_definition() -> io::Result<()> {
    let empty = TempDir::new_in("/tmp")?;
    fs_err::write(empty.path().join("backend.ts"), "throw new Error('unlock evaluated the declaration');")?;
    let output = Process::captured(engine(empty.path()).args(["state", "unlock", "container/web"]))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "{stderr}");
    assert!(stderr.contains("`container/web` is not a name") && !stderr.contains("unlock evaluated the declaration"), "{stderr}");
    Ok(())
}

#[test]
fn unlock_reports_a_local_environment_without_a_claim() -> io::Result<()> {
    let root = Project::new(r#"export default { schema: "<version>", backend: "tools" };"#)?;
    let output = Process::captured(root.command().args(["state", "unlock", "production"]))?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"claim on production: absent\n".as_slice(), b"".as_slice()));
    Ok(())
}

#[test]
fn unlock_names_the_missing_configuration_for_the_declared_store() -> io::Result<()> {
    let state = r#""s3Compatible": { bucket: "deployment-journal", endpoint: "https://storage.example", region: "us-east-1" }"#;
    let root = Project::new(&format!(r#"export default {{ schema: "<version>", backend: "tools", state: {{ {state} }} }};"#))?;
    let output = Process::captured(root.command().args(["state", "unlock", "production"]).env_remove("S3_ACCESS_KEY_ID"))?;
    let cause = "error: bucket `deployment-journal` of https://storage.example/ needs credential `S3_ACCESS_KEY_ID` with `S3_SECRET_ACCESS_KEY`, which is not set\n";
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()), (Ok(ExitCode::NoPerm), b"".as_slice(), cause.as_bytes()));
    Ok(())
}
