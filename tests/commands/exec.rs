use core::net::{Ipv4Addr, SocketAddr};
use core::{assert_matches, error::Error, time::Duration};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::process::{Command, Output, Stdio};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use sysexits::ExitCode;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdin};
use tokio::time::timeout;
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

fn package() -> io::Result<Project> {
    let project = Project::declaring(APPS)?;
    fs_err::write(project.path("web/package.json"), "{}")?;
    Ok(project)
}

async fn started(command: Command) -> io::Result<(Child, ChildStdin)> {
    let mut engine = tokio::process::Command::from(command).process_group(0).kill_on_drop(true).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let input = engine.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let output = engine.stdout.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
    timeout(ProcessFifo::TIMEOUT, output.read_u8()).await??;
    Ok((engine, input))
}

fn variable<'output>(output: &'output Output, name: &str) -> Option<&'output OsStr> {
    output.stdout.split(|&byte| byte == b'\n').find_map(|line| line.strip_prefix(name.as_bytes())?.strip_prefix(b"=")).map(OsStr::from_bytes)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PROCESS_STATUS]

#[rstest]
#[case::success("exit 0", 0)]
#[case::failure("exit 7", 7)]
#[case::signal("kill -TERM $$", 128 + Signal::TERM.as_raw())]
fn exec_ends_as_its_command_ended_with_its_bytes_on_their_streams(#[case] end: &str, #[case] status: i32) -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let bytes = 300_000;
    let output = shell(&project, &format!(r"head -c {bytes} /dev/zero; printf 'end\377\n'; printf 'said\001\r\n' >&2; {end}")).output()?;
    let printed = core::iter::repeat_n(0, bytes).chain(*b"end\xff\n").collect::<Vec<_>>();
    assert_eq!((output.status.code(), output.stdout, output.stderr.as_slice()), (Some(status), printed, b"said\x01\r\n".as_slice()), "{end}");
    Ok(())
}

#[rstest]
#[case::trapped(Signal::INT, "trap 'exit 9' INT; printf .; read -r line", 9)]
#[case::terminated(Signal::TERM, "printf .; exec cat", 128 + Signal::TERM.as_raw())]
#[case::hangup(Signal::HUP, "printf .; exec cat", 128 + Signal::HUP.as_raw())]
#[tokio::test]
async fn a_signal_reaches_the_command_which_decides_how_it_ends(#[case] signal: Signal, #[case] script: &str, #[case] status: i32) -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let (engine, _input) = started(shell(&project, script)).await?;
    let pid = engine.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(io::ErrorKind::NotFound)?;
    kill_process(pid, signal)?;
    let answer = timeout(ProcessFifo::TIMEOUT, engine.wait_with_output()).await??;
    assert_eq!(answer.status.code(), Some(status), "{signal:?}: {answer:?}");
    Ok(())
}

#[tokio::test]
async fn an_open_exec_outlives_the_time_its_preparation_may_take() -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let deadline = Duration::from_secs(3);
    let mut command = shell(&project, "printf .; exec cat");
    command.env("ZIRBANA_TIMEOUT", format!("{}s", deadline.as_secs()));
    let (mut engine, input) = started(command).await?;
    let early = timeout(deadline, engine.wait()).await;
    drop(input);
    let status = timeout(ProcessFifo::TIMEOUT, engine.wait()).await??;
    assert_matches!((early, ExitCode::try_from(status)), (Err(_), Ok(ExitCode::Ok)), "{status}");
    Ok(())
}

#[test]
fn a_command_keeps_its_status_when_nobody_reads_it() -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let answer = shell(&project, "yes | head -n 100000; exit 3").stdout(writer).stderr(Stdio::piped()).spawn()?.wait_with_output()?;
    assert_eq!(answer.status.code(), Some(3), "{answer:?}");
    Ok(())
}

// --- [ENVIRONMENT]

#[test]
fn a_command_gets_the_settings_of_its_app_and_of_no_other() -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let value = OsStr::from_bytes(b"value-\xff-raw");
    let inherited = ["ZIRBANA_APP_WORKER__TOKEN", "OTEL_EXPORTER_OTLP_ENDPOINT", "OTEL_EXPORTER_OTLP_PROTOCOL"];
    let output = project.engine(&["exec", "app:web", "--", "env"]).envs(inherited.map(|name| (name, "other"))).env(SECRET, value).env("OTEL_SERVICE_NAME", "worker").env("EDITOR", "vi").output()?;
    let names = ["ZIRBANA_LOG_LEVEL", "ZIRBANA_STRIPE_KEY", "OTEL_SERVICE_NAME", "EDITOR"];
    let read = |name: &str| variable(&output, name);
    assert_eq!(
        (ExitCode::try_from(output.status), names.map(read), inherited.map(read), read(SECRET)),
        (Ok(ExitCode::Ok), [OsStr::new("info"), value, OsStr::new("web"), OsStr::new("vi")].map(Some), inherited.map(|_| None), None),
        "environment of app:web"
    );
    Ok(())
}

#[test]
fn a_local_command_cannot_inherit_inputs_declared_only_in_a_named_environment() -> io::Result<()> {
    let project = Project::declaring(
        r#"apps: [{ id: "app:web", source: { node: { path: "web" } } }],
        environments: [{
            id: "environment:production",
            telemetry: { endpoint: "https://collector.example.org", headers: { authorization: "PRODUCTION_HEADER" } },
            daemons: [{ id: "daemon:sync", command: ["/bin/sh"], env: { TOKEN: { namedSecret: { name: "PRODUCTION_TOKEN" } } } }]
        }]"#,
    )?;
    let command = ["exec", "app:web", "--", "sh", "-c", r#"touch "$EDITOR" ${PRODUCTION_HEADER:+"$PRODUCTION_HEADER"} ${PRODUCTION_TOKEN:+"$PRODUCTION_TOKEN"}"#];
    let header = project.path("header");
    let token = project.path("token");
    let result = project.engine(&command).current_dir(project.path("worker")).env("EDITOR", "editor").env("PRODUCTION_HEADER", &header).env("PRODUCTION_TOKEN", &token).output()?;
    assert_eq!((ExitCode::try_from(result.status), fs_err::exists(project.path("web/editor"))?, fs_err::exists(header)?, fs_err::exists(token)?), (Ok(ExitCode::Ok), true, false, false), "{result:?}");
    Ok(())
}

#[rstest]
fn a_command_that_cannot_get_its_settings_never_starts(#[values("app:web", "app:ghost")] app: &str) -> io::Result<()> {
    let project = Project::declaring(APPS)?;
    let started = project.path("started");
    let answer = project.engine(&["exec", app, "--", "touch"]).arg(&started).output()?;
    assert_matches!((ExitCode::try_from(answer.status), fs_err::exists(started)?), (Ok(ExitCode::DataErr), false), "{app}: {answer:?}");
    Ok(())
}

// --- [DEPENDENCIES]

#[test]
fn exec_uses_a_peers_fixed_port_without_starting_its_database() -> io::Result<()> {
    let project = Project::declaring(
        r#"apps: [
            { id: "app:worker", source: { node: { path: "worker" } }, resources: { api: { process: "app:web/process:web" } } },
            { id: "app:web", source: { node: { path: "web" } }, resources: { db: { postgres: {} } },
              processes: { web: { port: 8080, env: { DATABASE_URL: { connectionField: { key: "db", field: "poolUrl" } } } } } }
        ]"#,
    )?;
    let docker = UnixListener::bind(project.docker())?;
    docker.set_nonblocking(true)?;
    let command = ["--timeout", "5s", "exec", "app:worker", "--", "sh", "-c", r#"echo "$ZIRBANA_API_HOST:$ZIRBANA_API_PORT""#];
    let answer = CommandOutput::capture(&mut project.engine(&command))?;
    let contacted = docker.accept().map(drop).map_err(|error| error.kind());
    assert_eq!(
        (answer.status, answer.stdout.trim().parse::<SocketAddr>(), contacted),
        (Ok(ExitCode::Ok), Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, 8080))), Err(io::ErrorKind::WouldBlock)),
        "{answer:?}"
    );
    Ok(())
}

#[test]
fn a_command_without_services_starts_beside_a_run_that_holds_the_checkout() -> Result<(), Box<dyn Error>> {
    let project = package()?;
    let generated = project.engine(&["generate"]).output()?;
    let _claim = project.claim(LOCAL)?;
    let answer = shell(&project, "touch started").output()?;
    assert_eq!(
        (ExitCode::try_from(generated.status), ExitCode::try_from(answer.status), fs_err::exists(project.path("web/started"))?),
        (Ok(ExitCode::Ok), Ok(ExitCode::Ok), true),
        "{generated:?}, {answer:?}"
    );
    Ok(())
}

#[test]
fn a_command_without_services_starts_before_the_run_that_holds_the_checkout_has_registered_it() -> Result<(), Box<dyn Error>> {
    let project = package()?;
    let checkout = checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&project.folder)?).name;
    let _starting = Lock::acquire(&EngineHome::User(project.home.path()).path(Location::CheckoutLock { project: &checkout }), Access::Exclusive)?;
    let answer = shell(&project, "touch started").env("ZIRBANA_TIMEOUT", "10s").output()?;
    assert_eq!((ExitCode::try_from(answer.status), fs_err::exists(project.path("web/started"))?), (Ok(ExitCode::Ok), true), "{answer:?}");
    Ok(())
}

// --- [WORKING_DIRECTORY]

#[rstest]
#[case::one_process_that_serves(r#"web: { port: 8080 }, work: { entry: ["true"], run: "release" }"#, 8080)]
#[case::no_process_that_serves(r#"work: { entry: ["true"] }"#, 3000)]
#[case::two_processes_that_serve("web: { port: 8080 }, admin: { port: 9090 }", 3000)]
fn a_command_starts_in_the_folder_of_its_app_with_the_port_the_app_serves_on(#[case] processes: &str, #[case] port: u16) -> io::Result<()> {
    let project = Project::declaring(&format!(r#"apps: [{{ id: "app:web", source: {{ node: {{ path: "./web" }} }}, processes: {{ {processes} }} }}]"#))?;
    let mut command = project.engine(&["exec", "app:web", "--", "env"]);
    let answer = command.current_dir(project.path("worker")).env("PORT", "3000").env("PWD", project.folder.path()).output()?;
    let folder = fs_err::canonicalize(project.path("web"))?;
    let assigned = variable(&answer, "PORT").and_then(OsStr::to_str).map(str::parse::<u16>).transpose().map_err(io::Error::other)?;
    assert_eq!((ExitCode::try_from(answer.status), variable(&answer, "PWD"), assigned), (Ok(ExitCode::Ok), Some(folder.as_os_str()), Some(port)), "{answer:?}");
    Ok(())
}
