use core::net::{Ipv4Addr, SocketAddr};
use core::{assert_matches, error::Error, time::Duration};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::process::{Command, Output, Stdio};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdin};
use tokio::time::timeout;
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_filesystem::locks::{Access, LockFile};

use super::{CommandOutput, Project, WITHIN, given_time};

// --- [FIXTURES] ------------------------------------------------------------------------

const SECRET: &str = "ZIRBANA_APP_WEB__STRIPE_KEY";

fn apps() -> io::Result<Project> {
    Project::declaring(&json!({ "apps": [
        { "id": "app:web", "source": { "node": { "path": "./web" } }, "settings": { "logLevel": "info", "stripeKey": { "secret": {} } } },
        { "id": "app:worker", "source": { "node": { "path": "./worker" } } }
    ] }))
}

fn shell(project: &Project, script: &str) -> Command {
    let mut command = project.engine(&["exec", "app:web", "--", "sh", "-c", script]);
    command.env(SECRET, "sk-1");
    command
}

fn package() -> io::Result<Project> {
    let project = apps()?;
    fs_err::write(project.path("web/package.json"), "{}")?;
    Ok(project)
}

async fn started(command: Command) -> io::Result<(Child, ChildStdin)> {
    let mut engine = tokio::process::Command::from(command).process_group(0).kill_on_drop(true).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let input = engine.stdin.take().ok_or(ErrorKind::BrokenPipe)?;
    let output = engine.stdout.as_mut().ok_or(ErrorKind::BrokenPipe)?;
    timeout(WITHIN, output.read_u8()).await??;
    Ok((engine, input))
}

fn variable<'output>(output: &'output Output, name: &str) -> Option<&'output OsStr> {
    output.stdout.split(|&byte| byte == b'\n').find_map(|line| line.strip_prefix(name.as_bytes())?.strip_prefix(b"=")).map(OsStr::from_bytes)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PROCESS_STATUS]

#[rstest]
#[case::failure("exit 7", 7)]
#[case::signal("kill -TERM $$", 128 + Signal::TERM.as_raw())]
fn exec_ends_as_its_command_ended_with_its_bytes_on_their_streams(#[case] end: &str, #[case] status: i32) -> io::Result<()> {
    let project = apps()?;
    let bytes = 300_000;
    let output = shell(&project, &format!(r"head -c {bytes} /dev/zero; printf 'end\377\n'; printf 'said\001\r\n' >&2; {end}")).output()?;
    let printed = core::iter::repeat_n(0, bytes).chain(*b"end\xff\n").collect::<Vec<_>>();
    assert_eq!((output.status.code(), output.stdout, output.stderr.as_slice()), (Some(status), printed, b"said\x01\r\n".as_slice()), "{end}");
    Ok(())
}

#[rstest]
#[case::trapped(Signal::INT, "trap 'exit 9' INT; printf .; read -r line", 9)]
#[case::hangup(Signal::HUP, "printf .; exec cat", 128 + Signal::HUP.as_raw())]
#[tokio::test]
async fn a_signal_reaches_the_command_which_decides_how_it_ends(#[case] signal: Signal, #[case] script: &str, #[case] status: i32) -> io::Result<()> {
    let project = apps()?;
    let (engine, _input) = started(shell(&project, script)).await?;
    let pid = engine.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(ErrorKind::NotFound)?;
    kill_process(pid, signal)?;
    let answer = timeout(WITHIN, engine.wait_with_output()).await??;
    assert_eq!(answer.status.code(), Some(status), "{signal:?}: {answer:?}");
    Ok(())
}

#[tokio::test]
async fn an_open_exec_outlives_the_time_its_preparation_may_take() -> io::Result<()> {
    let project = apps()?;
    let preparing = async |limit: Duration| {
        let mut command = project.engine_within(limit, &["exec", "app:web", "--", "sh", "-c", "printf .; exec cat"]);
        command.env(SECRET, "sk-1");
        match started(command).await {
            Ok((engine, input)) => Ok(Some((limit, engine, input))),
            Err(ended) if ended.kind() == ErrorKind::UnexpectedEof => Ok(None),
            Err(failed) => Err(failed),
        }
    };
    let (limit, mut engine, input) = given_time(preparing).await?;
    let early = timeout(limit, engine.wait()).await;
    drop(input);
    let status = timeout(WITHIN, engine.wait()).await??;
    assert_matches!((early, ExitCode::try_from(status)), (Err(_), Ok(ExitCode::Ok)), "{status} with a limit of {limit:?}");
    Ok(())
}

#[test]
fn a_command_keeps_its_status_when_nobody_reads_it() -> io::Result<()> {
    let project = apps()?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let answer = shell(&project, "yes | head -n 100000; exit 3").stdout(writer).stderr(Stdio::piped()).spawn()?.wait_with_output()?;
    assert_eq!(answer.status.code(), Some(3), "{answer:?}");
    Ok(())
}

// --- [ENVIRONMENT]

#[test]
fn a_command_runs_in_the_folder_of_its_app_with_the_settings_of_that_app_and_of_no_other() -> io::Result<()> {
    let secret = |name: &str| json!({ "secret": { "name": name } });
    let project = Project::declaring(&json!({
        "apps": [
            {
                "id": "app:web", "source": { "node": { "path": "./web" } }, "settings": { "logLevel": "info", "stripeKey": { "secret": {} } },
                "files": { "/etc/web/key": secret("KEY_OF_A_FILE") }, "processes": { "web": { "port": 8080 }, "work": { "entry": ["true"], "run": "release" } }
            },
            { "id": "app:worker", "source": { "node": { "path": "./worker" } } }
        ],
        "environments": [{
            "id": "environment:production", "telemetry": { "endpoint": "https://collector.example.org", "headers": { "authorization": "PRODUCTION_HEADER" } },
            "daemons": [{ "id": "daemon:sync", "command": ["/bin/sh"], "env": { "TOKEN": secret("PRODUCTION_TOKEN") } }]
        }]
    }))?;
    let raw = OsStr::from_bytes(b"value-\xff-raw");
    let withheld = [SECRET, "ZIRBANA_APP_WORKER__TOKEN", "OTEL_EXPORTER_OTLP_ENDPOINT", "OTEL_EXPORTER_OTLP_PROTOCOL", "PRODUCTION_HEADER", "PRODUCTION_TOKEN"];
    let inherited = [("OTEL_SERVICE_NAME", "worker"), ("EDITOR", "vi"), ("PORT", "3000")];
    let mut command = project.engine(&["exec", "app:web", "--", "env"]);
    command.current_dir(project.path("worker")).env("PWD", project.folder.path()).envs(withheld.map(|name| (name, "other"))).envs(inherited).env(SECRET, raw);
    let output = command.output()?;
    let folder = fs_err::canonicalize(project.path("web"))?;
    let given = [
        ("PWD", folder.as_os_str()),
        ("PORT", OsStr::new("8080")),
        ("ZIRBANA_LOG_LEVEL", OsStr::new("info")),
        ("ZIRBANA_STRIPE_KEY", raw),
        ("OTEL_SERVICE_NAME", OsStr::new("web")),
        ("EDITOR", OsStr::new("vi")),
    ];
    let expected = given.map(|(name, value)| (name, Some(value))).into_iter().chain(withheld.map(|name| (name, None))).collect::<Vec<_>>();
    let received = expected.iter().map(|&(name, _)| (name, variable(&output, name))).collect::<Vec<_>>();
    assert_eq!((ExitCode::try_from(output.status), received), (Ok(ExitCode::Ok), expected), "{output:?}");
    Ok(())
}

#[rstest]
#[case::no_process_serves(json!({ "work": { "entry": ["true"] } }))]
#[case::two_processes_serve(json!({ "web": { "port": 8080 }, "admin": { "port": 9090 } }))]
fn a_command_keeps_the_port_of_its_caller_unless_one_process_serves(#[case] processes: Value) -> io::Result<()> {
    let project = Project::declaring(&json!({ "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "processes": processes }] }))?;
    let output = project.engine(&["exec", "app:web", "--", "env"]).env("PORT", "3000").output()?;
    assert_eq!((ExitCode::try_from(output.status), variable(&output, "PORT")), (Ok(ExitCode::Ok), Some(OsStr::new("3000"))), "{output:?}");
    Ok(())
}

#[rstest]
fn a_command_that_cannot_get_its_settings_never_starts(#[values("app:web", "app:ghost")] app: &str) -> io::Result<()> {
    let project = apps()?;
    let started = project.path("started");
    let answer = project.engine(&["exec", app, "--", "touch"]).arg(&started).output()?;
    assert_matches!((ExitCode::try_from(answer.status), fs_err::exists(started)?), (Ok(ExitCode::DataErr), false), "{app}: {answer:?}");
    Ok(())
}

// --- [DEPENDENCIES]

#[test]
fn exec_gives_a_peer_one_lasting_address_without_starting_its_database() -> io::Result<()> {
    let project = Project::declaring(&json!({ "apps": [
        { "id": "app:worker", "source": { "node": { "path": "worker" } }, "resources": { "api": { "process": "app:web/process:web" } } },
        {
            "id": "app:web", "source": { "node": { "path": "web" } }, "resources": { "db": { "postgres": {} } },
            "processes": { "web": { "port": 8080, "env": { "DATABASE_URL": { "output": { "from": "app:web/database:db", "field": "poolUrl" } } } } }
        }
    ] }))?;
    let docker = UnixListener::bind(project.docker())?;
    docker.set_nonblocking(true)?;
    let command = ["--timeout", "5s", "exec", "app:worker", "--", "sh", "-c", r#"echo "$ZIRBANA_API_HOST:$ZIRBANA_API_PORT""#];
    let answers = [CommandOutput::capture(&mut project.engine(&command))?, CommandOutput::capture(&mut project.engine(&command))?];
    let [first, second] = answers.each_ref().map(|answer| answer.stdout.trim().parse::<SocketAddr>().ok());
    let contacted = docker.accept().map(drop).map_err(|error| error.kind());
    assert_eq!((first.map(|address| address.ip()), second, contacted), (Some(Ipv4Addr::LOCALHOST.into()), first, Err(ErrorKind::WouldBlock)), "{answers:?}");
    Ok(())
}

#[tokio::test]
async fn a_command_without_services_starts_beside_a_run_that_holds_the_checkout() -> Result<(), Box<dyn Error>> {
    let project = package()?;
    let generated = project.engine(&["generate"]).output()?;
    let _claim = project.claim(LOCAL).await?;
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
    let _starting = LockFile::new(EngineHome::User(project.home.path()).path(Location::CheckoutLock { project: &checkout })).lock(Access::Exclusive)?;
    let answer = shell(&project, "touch started").env("ZIRBANA_TIMEOUT", "10s").output()?;
    assert_eq!((ExitCode::try_from(answer.status), fs_err::exists(project.path("web/started"))?), (Ok(ExitCode::Ok), true), "{answer:?}");
    Ok(())
}
