//! `zirbana exec <app> -- <command>`, run as the built binary over an app that needs no part, so no Docker: its command runs with its app's
//! settings and OpenTelemetry's variables set, on a raw pseudo-terminal for each output stream, in the engine's own process group, and the
//! engine exits with its status; a secret its caller's environment lacks and an app the definition lacks are refused before any command runs
//! (`SHAPE.md` sections 04 and 05.1, decisions 335, 473, 580, and 594).
//!
//! An app's parts, which only Docker starts, are the live case `live-tests/tests/up_serves_an_app.rs`.

use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use rstest::rstest;
use sysexits::ExitCode;
use tempfile::TempDir;

/// A fresh directory holding the definition, under the target folder, where Node finds the repository's `node_modules`.
fn folder() -> io::Result<TempDir> {
    /// A definition of backend `tools` whose one app `web`, on a node source no folder holds, reads a plain setting and a secret.
    const DEFINITION: &str = concat!(
        r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:web", source: { node: { folder: "./web" } }, "#,
        r#"settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#,
    );
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    fs_err::write(root.path().join("backend.ts"), DEFINITION.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    Ok(root)
}

/// `exec web` of the definition in `root` running `sh -c <script>`, under a home of `root`'s own, with `ZIRBANA_STRIPE_KEY` where `secret` is
/// one, and its output.
fn exec(root: &Path, app: &str, script: &str, secret: Option<&str>) -> io::Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    command.args(["exec", app, "--", "sh", "-c", script]).current_dir(root).env("HOME", root).env_remove("ZIRBANA_STRIPE_KEY").stdin(Stdio::null());
    if let Some(secret) = secret {
        command.env("ZIRBANA_STRIPE_KEY", secret);
    }
    command.output()
}

/// The status a process exits with for `code`.
fn status(code: ExitCode) -> i32 { i32::from(u8::from(code)) }

/// The status, stdout, and stderr of `output`, its streams as text.
fn read(output: &Output) -> (Option<i32>, String, String) { (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned()) }

#[rstest]
#[case::exits_zero("exit 0", 0)]
#[case::exits_seven("exit 7", 7)]
#[case::ended_by_a_signal("kill -TERM $$", 128 + 15)]
fn exec_exits_with_its_commands_status(#[case] script: &str, #[case] status: i32) -> io::Result<()> {
    let root = folder()?;
    let (code, _, stderr) = read(&exec(root.path(), "web", script, Some("sk_test"))?);
    assert_eq!(code, Some(status), "decision 473: its command's status, 128 and the signal's number where a signal ended it: {stderr}");
    Ok(())
}

#[test]
fn exec_sets_its_apps_settings_and_opentelemetrys_variables_and_keeps_its_callers_secret() -> io::Result<()> {
    let root = folder()?;
    let script = r#"printf '%s|%s|%s|%s|%s' "$ZIRBANA_LOG_LEVEL" "$ZIRBANA_STRIPE_KEY" "$OTEL_SERVICE_NAME" "$OTEL_EXPORTER_OTLP_PROTOCOL" "$OTEL_NODE_RESOURCE_DETECTORS""#;
    let (code, stdout, stderr) = read(&exec(root.path(), "web", script, Some("sk_test"))?);
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "info|sk_test|web|http/protobuf|env,host,os,process"),
        "SHAPE 05.1 and decisions 335 and 580: the plain setting's value, the secret from the caller, the app's name, and the node app's detectors: {stderr}"
    );
    Ok(())
}

#[test]
fn exec_refuses_a_secret_its_callers_environment_lacks_by_name_and_runs_nothing() -> io::Result<()> {
    let root = folder()?;
    let ran = root.path().join("ran");
    let (code, stdout, stderr) = read(&exec(root.path(), "web", &format!("touch '{}'", ran.display()), None)?);
    assert_eq!(
        (code, stdout.as_str(), stderr.contains("`ZIRBANA_STRIPE_KEY`"), fs_err::exists(&ran)?),
        (Some(status(ExitCode::Config)), "", true, false),
        "decision 335: a missing secret refused by its variable, and no command started: {stderr}"
    );
    Ok(())
}

#[test]
fn exec_of_an_app_the_definition_lacks_names_each_app_it_holds() -> io::Result<()> {
    let root = folder()?;
    let (code, _, stderr) = read(&exec(root.path(), "ghost", "exit 0", Some("sk_test"))?);
    assert_eq!((code, stderr.contains("`ghost`") && stderr.contains("`web`")), (Some(status(ExitCode::Usage)), true), "decision 473: `exec` takes an app of the definition: {stderr}");
    Ok(())
}

#[test]
fn exec_gives_each_output_stream_a_raw_terminal_of_its_own_in_the_engines_process_group() -> io::Result<()> {
    let root = folder()?;
    let script = "test -t 1 && test -t 2 && printf 'terminals\\n'; printf 'apart\\n' >&2; ps -o pgid= -p $$; ps -o pgid= -p $PPID";
    let (code, stdout, stderr) = read(&exec(root.path(), "web", script, Some("sk_test"))?);
    let lines = stdout.split_inclusive('\n').collect::<Vec<_>>();
    let groups = lines.iter().skip(1).map(|line| line.trim().to_owned()).collect::<Vec<_>>();
    assert_eq!(
        (code, lines.first().copied(), stderr.as_str(), groups.len(), groups.iter().all(|group| Some(group) == groups.first())),
        (Some(0), Some("terminals\n"), "apart\n", 2, true),
        "decision 594: both streams terminals kept apart, a newline unchanged as output processing is off, and decision 473: one process group"
    );
    Ok(())
}
