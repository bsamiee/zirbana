use core::time::Duration;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};

use super::Group;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn folder() -> io::Result<TempDir> {
    const DEFINITION: &str = concat!(
        r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:web", source: { node: { folder: "./web" } }, "#,
        r#"settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#,
    );
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    fs_err::write(root.path().join("backend.ts"), DEFINITION.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    Ok(root)
}

fn engine(root: &Path, app: &str, command: &[&str], secret: Option<&OsStr>) -> Command {
    let mut launched = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    launched.args(["exec", app, "--"]).args(command).current_dir(root).env("HOME", root).stdin(Stdio::null());
    launched.env("ZIRBANA_APP_OTHER__STRIPE_KEY", "different").env_remove("ZIRBANA_LOG").env_remove("ZIRBANA_APP_WEB__STRIPE_KEY");
    launched.envs(secret.map(|value| ("ZIRBANA_APP_WEB__STRIPE_KEY", value)));
    launched
}

fn exec(root: &Path, app: &str, script: &str, secret: Option<&OsStr>) -> Command { engine(root, app, &["sh", "-c", script], secret) }

fn status(code: ExitCode) -> i32 { i32::from(u8::from(code)) }

fn read(output: &Output) -> (Option<i32>, String, String) { (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned()) }

// --- [STATUS]

#[rstest]
#[case::exits_zero("exit 0", 0)]
#[case::exits_seven("exit 7", 7)]
#[case::ended_by_a_signal("kill -TERM $$", 128 + 15)]
fn exec_exits_with_its_commands_status(#[case] script: &str, #[case] status: i32) -> io::Result<()> {
    let root = folder()?;
    let (code, _, stderr) = read(&exec(root.path(), "web", script, Some(OsStr::new("sk_test"))).output()?);
    assert_eq!(code, Some(status), "its command's status, 128 and the signal's number where a signal ended it: {stderr}");
    Ok(())
}

#[test]
fn exec_of_a_program_this_computer_lacks_exits_with_the_engines_status() -> io::Result<()> {
    let root = folder()?;
    let (code, stdout, stderr) = read(&engine(root.path(), "web", &["zirbana-absent-program"], Some(OsStr::new("sk_test"))).output()?);
    assert_eq!(
        (code, stdout.as_str(), stderr.starts_with("error:")),
        (Some(status(ExitCode::NoInput)), "", true),
        "no command started, so the engine's own status of a file not found, where a shell gives 127: {stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn exec_passes_on_an_interrupt_its_terminal_did_not_send() -> io::Result<()> {
    let root = folder()?;
    let script = "trap 'exit 9' INT; printf 'ready\\n'; while :; do sleep 1; done";
    let mut command = tokio::process::Command::from(exec(root.path(), "web", script, Some(OsStr::new("sk_test"))));
    let mut child = command.process_group(0).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn()?;
    let id = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(ErrorKind::NotFound)?;
    let _group = Group(id);
    let stdout = child.stdout.take().ok_or(ErrorKind::NotFound)?;
    let ready = tokio::time::timeout(Duration::from_secs(60), BufReader::new(stdout).lines().next_line()).await??;
    assert_eq!(ready.as_deref(), Some("ready"));
    kill_process(id, Signal::INT)?;
    let ended = tokio::time::timeout(Duration::from_secs(10), child.wait()).await??;
    assert_eq!(ended.code(), Some(9), "an `INT` sent to `exec` alone, in a process group no terminal holds in front, reaches its command, whose trap exits 9");
    Ok(())
}

// --- [OUTPUT]

#[test]
fn exec_gives_each_output_stream_a_raw_terminal_of_its_own_in_the_engines_process_group() -> io::Result<()> {
    let root = folder()?;
    let script = "test -t 1 && test -t 2 && printf 'terminals\\n'; printf 'apart\\n' >&2; ps -o pgid= -p $$; ps -o pgid= -p $PPID";
    let (code, stdout, stderr) = read(&exec(root.path(), "web", script, Some(OsStr::new("sk_test"))).output()?);
    let lines = stdout.split_inclusive('\n').collect::<Vec<_>>();
    let groups = lines.iter().skip(1).map(|line| line.trim().to_owned()).collect::<Vec<_>>();
    assert_eq!(
        (code, lines.first().copied(), stderr.as_str(), groups.len(), groups.iter().all(|group| Some(group) == groups.first())),
        (Some(0), Some("terminals\n"), "apart\n", 2, true),
        "both streams terminals kept apart, a newline unchanged as output processing is off, and one process group"
    );
    Ok(())
}

#[tokio::test]
async fn exec_ends_with_its_command_while_a_background_process_still_writes_to_its_terminal() -> io::Result<()> {
    let root = folder()?;
    fs_err::tokio::write(root.path().join("writing"), "").await?;
    let script = "yes x | head -n 500000; while [ -e writing ]; do printf 'y\\n' || exit; done & exit 5";
    let mut command = tokio::process::Command::from(exec(root.path(), "web", script, Some(OsStr::new("sk_test"))));
    let child = command.process_group(0).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
    let id = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(ErrorKind::NotFound)?;
    let _group = Group(id);
    let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output()).await??;
    fs_err::tokio::remove_file(root.path().join("writing")).await?;
    let (code, stdout, stderr) = read(&output);
    assert_eq!(
        (code, stdout.matches('x').count()),
        (Some(5), 500_000),
        "the command's status and each line it wrote within 60 s, while `yes` writes to the same terminal until the case ends: {stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn exec_keeps_its_commands_status_when_its_caller_stops_reading() -> io::Result<()> {
    let root = folder()?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let mut command = tokio::process::Command::from(exec(root.path(), "web", "yes line | head -n 100000; exit 3", Some(OsStr::new("sk_test"))));
    let output = tokio::time::timeout(Duration::from_secs(60), command.stdout(writer).stderr(Stdio::piped()).kill_on_drop(true).spawn()?.wait_with_output()).await??;
    let (code, _, stderr) = read(&output);
    assert_eq!(code, Some(3), "the command's status within 60 s, its output past what a terminal holds read on and dropped once the caller's reader closed: {stderr}");
    Ok(())
}

#[tokio::test]
async fn exec_keeps_its_commands_status_and_reports_the_output_it_could_not_write() -> io::Result<()> {
    let root = folder()?;
    let zirbana = exec(root.path(), "web", "yes line | head -n 300000; exit 3", Some(OsStr::new("sk_test")));
    let mut capped = tokio::process::Command::new("sh");
    capped.args(["-c", r#"trap '' XFSZ; ulimit -f 64; exec "$0" "$@""#]).arg(zirbana.get_program()).args(zirbana.get_args());
    let carried = zirbana.get_envs().fold(&mut capped, |command, (name, value)| match value {
        Some(value) => command.env(name, value),
        None => command.env_remove(name),
    });
    carried.current_dir(&root).stdin(Stdio::null());
    let file = fs_err::tokio::File::create(root.path().join("capped")).await?.into_std().await.into_file();
    let output = tokio::time::timeout(Duration::from_secs(60), capped.stdout(file).stderr(Stdio::piped()).kill_on_drop(true).spawn()?.wait_with_output()).await??;
    let (code, _, stderr) = read(&output);
    assert_eq!(
        (code, stderr.contains("relay the command's output to the caller")),
        (Some(3), true),
        "the command's status within 60 s, its output past the file's size limit read on and dropped, and the failed write reported: {stderr}"
    );
    Ok(())
}

// --- [VALUES]

#[rstest]
#[case::text(b"sk_test".as_slice())]
#[case::bytes_not_utf8(b"sk_\xfftest".as_slice())]
fn exec_sets_its_apps_settings_and_opentelemetrys_variables_and_keeps_its_callers_secret(#[case] secret: &[u8]) -> io::Result<()> {
    let root = folder()?;
    let script = concat!(
        r#"test -z "$ZIRBANA_APP_OTHER__STRIPE_KEY" && printf '%s|%s|%s|%s|%s' "$ZIRBANA_LOG_LEVEL" "$ZIRBANA_STRIPE_KEY" "#,
        r#""$OTEL_SERVICE_NAME" "$OTEL_EXPORTER_OTLP_PROTOCOL" "$OTEL_NODE_RESOURCE_DETECTORS""#,
    );
    let output = exec(root.path(), "web", script, Some(OsStr::from_bytes(secret))).output()?;
    assert_eq!(
        (output.status.code(), output.stdout),
        (Some(0), [b"info|".as_slice(), secret, b"|web|http/protobuf|env,host,os,process"].concat()),
        "the plain setting's value, the secret's bytes from the caller, the app's name, and the node app's detectors: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn exec_refuses_a_secret_its_callers_environment_lacks_by_name_and_runs_nothing() -> io::Result<()> {
    let root = folder()?;
    let ran = root.path().join("ran");
    let (code, stdout, stderr) = read(&exec(root.path(), "web", &format!("touch '{}'", ran.display()), None).output()?);
    assert_eq!(
        (code, stdout.as_str(), stderr.contains("`ZIRBANA_APP_WEB__STRIPE_KEY`"), fs_err::exists(&ran)?),
        (Some(status(ExitCode::Config)), "", true, false),
        "a missing secret refused by its variable, and no command started: {stderr}"
    );
    Ok(())
}

#[test]
fn exec_of_an_app_the_definition_lacks_names_each_app_it_holds() -> io::Result<()> {
    let root = folder()?;
    let (code, _, stderr) = read(&exec(root.path(), "ghost", "exit 0", Some(OsStr::new("sk_test"))).output()?);
    assert_eq!((code, stderr.contains("`ghost`") && stderr.contains("`web`")), (Some(status(ExitCode::Usage)), true), "`exec` takes an app of the definition: {stderr}");
    Ok(())
}
