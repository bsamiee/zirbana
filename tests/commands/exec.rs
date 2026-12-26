use core::error::Error;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::process::{Command, Stdio};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::checkout;
use zirbana_filesystem::locks::{Access, Lock};

use super::{CommandOutput, ProcessFifo, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const APPS: &str = r#"apps: [
    { id: "app:web", source: { node: { path: "./web" } }, settings: { logLevel: "info", stripeKey: { secret: {} } } },
    { id: "app:worker", source: { node: { path: "./worker" } } },
]"#;

const SECRET: &str = "ZIRBANA_APP_WEB__STRIPE_KEY";

fn shell(project: &Project, script: &str) -> Command {
    let mut command = project.engine(&["exec", "app:web", "--", "sh", "-c", script]);
    command.env(SECRET, "sk-1");
    command
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::success("exit 0", 0)]
#[case::failure("exit 7", 7)]
#[case::signal("kill -TERM $$", 128 + 15)]
fn exec_ends_as_its_command_ended_with_its_bytes_on_their_streams(#[case] end: &str, #[case] status: i32) -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let output = shell(&project, &format!(r"head -c 300000 /dev/zero; printf 'end\377\n'; printf 'said\001\r\n' >&2; {end}")).output()?;
    let printed = [vec![0; 300_000].as_slice(), b"end\xff\n"].concat();
    assert_eq!((output.status.code(), output.stdout == printed, output.stderr.as_slice()), (Some(status), true, b"said\x01\r\n".as_slice()), "{} bytes", output.stdout.len());
    Ok(())
}

#[test]
fn a_command_gets_the_settings_of_its_app_and_of_no_other() -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let value = OsString::from_vec(b"value-\xff-raw".to_vec());
    let names = ["ZIRBANA_LOG_LEVEL", "ZIRBANA_STRIPE_KEY", "OTEL_SERVICE_NAME", "OTEL_EXPORTER_OTLP_ENDPOINT", "OTEL_EXPORTER_OTLP_PROTOCOL", SECRET, "ZIRBANA_APP_WORKER__TOKEN", "EDITOR"];
    let script = names.map(|name| format!(r#"printf '%s\n' "${{{name}-unset}}""#)).join(";");
    let mut command = shell(&project, &script);
    command.env(SECRET, &value).env("ZIRBANA_APP_WORKER__TOKEN", "other").env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector.example").env("EDITOR", "vi");
    let output = command.output()?;
    let want = [OsStr::new("info"), &value, OsStr::new("web"), OsStr::new("unset"), OsStr::new("unset"), OsStr::new("unset"), OsStr::new("unset"), OsStr::new("vi"), OsStr::new("")];
    assert_eq!(output.stdout.split(|&byte| byte == b'\n').map(OsStr::from_bytes).collect::<Vec<_>>(), want);
    Ok(())
}

#[rstest]
#[case::missing_secret("app:web", SECRET)]
#[case::undeclared_app("app:ghost", "`worker`")]
fn a_command_that_cannot_get_its_settings_never_starts(#[case] app: &str, #[case] named: &str) -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let answer = CommandOutput::capture(&mut project.engine(&["exec", app, "--", "touch", "started"]))?;
    assert_eq!((answer.status, answer.stderr.contains(named), fs_err::exists(project.path("web/started"))?), (Some(65), true, false), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_signal_reaches_the_command_which_decides_how_it_ends() -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let script = "exec 3>alive; trap 'echo asked; exit 9' INT; echo ready >&3; while :; do sleep 0.05; done";
    let engine = shell(&project, script).stdout(Stdio::piped()).spawn()?;
    let _alive = fifo.wait_for_writer()?;
    kill_process(Pid::from_child(&engine), Signal::INT)?;
    let ended = CommandOutput::from(engine.wait_with_output()?);
    assert_eq!((ended.status, ended.stdout.as_str()), (Some(9), "asked\n"));
    Ok(())
}

#[test]
fn a_command_keeps_its_status_when_nobody_reads_it() -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let ended = CommandOutput::from(shell(&project, "yes | head -n 100000; echo finished >&2; exit 3").stdout(writer).stderr(Stdio::piped()).spawn()?.wait_with_output()?);
    assert_eq!((ended.status, ended.stderr.as_str()), (Some(3), "finished\n"));
    Ok(())
}

#[test]
fn a_command_without_services_starts_beside_a_run_that_holds_the_checkout() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[("backend.ts", &format!(r#"export default {{ schema: "<version>", backend: "tools", {APPS} }};"#)), ("web/package.json", "{}")])?;
    let generated = CommandOutput::capture(&mut project.engine(&["generate"]))?;
    let _claim = project.claim(LOCAL)?;
    let answer = CommandOutput::capture(&mut shell(&project, "echo started"))?;
    assert_eq!(answer, CommandOutput { status: Some(0), stdout: "started\n".to_owned(), stderr: String::new() }, "after {generated:?}");
    Ok(())
}

#[test]
fn a_command_without_services_starts_before_the_run_that_holds_the_checkout_has_registered_it() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[("backend.ts", &format!(r#"export default {{ schema: "<version>", backend: "tools", {APPS} }};"#)), ("web/package.json", "{}")])?;
    let checkout = checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&project.folder)?).name;
    let _starting = Lock::acquire(&EngineHome::User(project.home.path()).path(Location::CheckoutLock { project: &checkout }), Access::Exclusive)?;
    let answer = CommandOutput::capture(shell(&project, "echo started").env("ZIRBANA_TIMEOUT", "10s"))?;
    assert_eq!(answer, CommandOutput { status: Some(0), stdout: "started\n".to_owned(), stderr: String::new() });
    Ok(())
}

#[rstest]
#[case::one_process_that_serves(r#"web: { port: 8080 }, work: { entry: ["true"], run: "release" }"#, "8080")]
#[case::no_process_that_serves(r#"work: { entry: ["true"] }"#, "3000")]
#[case::two_processes_that_serve("web: { port: 8080 }, admin: { port: 9090 }", "3000")]
fn a_command_starts_in_the_folder_of_its_app_with_the_port_the_app_serves_on(#[case] processes: &str, #[case] port: &str) -> io::Result<()> {
    let project = Project::declaring(&format!(r#"apps: [{{ id: "app:web", source: {{ node: {{ path: "./web" }} }}, processes: {{ {processes} }} }}]"#))?;
    let answer = CommandOutput::capture(project.engine(&["exec", "app:web", "--", "sh", "-c", r#"pwd -P; echo "$PORT""#]).env("PORT", "3000"))?;
    let stated = CommandOutput::capture(project.engine(&["exec", "app:web", "--", "printenv", "PWD", "PORT"]).env("PORT", "3000").env("PWD", project.folder.path()))?;
    let folder = fs_err::canonicalize(project.path("web"))?;
    let want = CommandOutput { status: Some(0), stdout: format!("{}\n{port}\n", folder.display()), stderr: String::new() };
    assert_eq!((&answer, &stated), (&want, &want));
    Ok(())
}
