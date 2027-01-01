use core::iter;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use rstest::rstest;
use rustix::process::Signal;
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::sleep;
use zirbana::reference::LOCAL;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Backend, Process, ProcessRun, Unnamed, app, backend, daemon, environment, node, secret, telemetry};
use zirbana_deployment::host::paths::Location;
use zirbana_filesystem::locks::{Access, LockFile};

use super::{Invocation, ProcessFifo, Project, WITHIN, hurried, unread};

// --- [VALUES] --------------------------------------------------------------------------

const SECRET: &str = "ZIRBANA_APP_WEB__STRIPE_KEY";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn variable<'printed>(printed: &'printed [u8], name: &str) -> Option<&'printed OsStr> {
    printed.split(|&byte| byte == b'\n').find_map(|line| line.strip_prefix(name.as_bytes())?.strip_prefix(b"=")).map(OsStr::from_bytes)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn web() -> App { app("web", node("./web")).settings("logLevel", "info").settings("stripeKey", secret(Unnamed)) }
fn beside_a_worker(web: App) -> Backend { backend("tools").apps([web, app("worker", node("./worker"))]) }

fn shell(project: &Project, script: &str) -> Command {
    let mut command = project.engine(&["exec", "app:web", "--", "sh", "-c", script]);
    command.env(SECRET, "sk-1");
    command
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PROCESS_STATUS]

#[rstest]
#[case::failure("exit 7", 7)]
#[case::signal("kill -TERM $$", 128 + Signal::TERM.as_raw())]
#[tokio::test]
async fn exec_ends_as_its_command_ended_with_its_bytes_on_their_streams(#[case] end: &str, #[case] status: i32) -> Outcome {
    let bytes = 300_000;
    let script = format!(r"head -c {bytes} /dev/zero; printf 'end\377\n'; printf 'said\001\r\n' >&2; {end}");
    let output = shell(&Project::declaring(&beside_a_worker(web()))?, &script).within(WITHIN).await?;
    let printed = iter::repeat_n(0, bytes).chain(*b"end\xff\n").collect::<Vec<_>>();
    assert_eq!((output.status.code(), output.stdout == printed, output.stderr.as_slice()), (Some(status), true, b"said\x01\r\n".as_slice()), "{end}");
    Ok(())
}

#[rstest]
#[case::trapped(Signal::INT, "trap 'exit 9' INT; exec 3>alive 4<hold; echo holding >&3; read -r line <&4", 9)]
#[case::hangup(Signal::HUP, "exec 3>alive 4<hold; echo holding >&3; exec cat <&4", 128 + Signal::HUP.as_raw())]
#[tokio::test]
async fn a_signal_reaches_the_command_which_decides_how_it_ends(#[case] signal: Signal, #[case] script: &str, #[case] status: i32) -> Outcome {
    let project = Project::declaring(&beside_a_worker(web()))?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let mut engine = shell(&project, script).process_group(0).start()?;
    let program = engine.until(fifo.started()).await??;
    engine.signal(signal)?;
    let answer = engine.ended(WITHIN).await?;
    assert_eq!(answer.status.code(), Some(status), "{answer:?}");
    program.ended().await
}

#[tokio::test]
async fn an_open_exec_outlives_the_time_its_preparation_may_take() -> Outcome {
    let project = Project::declaring(&beside_a_worker(web()))?;
    let fifo = ProcessFifo::new(&project.path("web"))?;
    let (limit, mut engine, program) = hurried(&mut shell(&project, ProcessFifo::HOLDING), || fifo.started()).await?;
    engine.until(sleep(limit)).await?;
    drop(program);
    engine.text().await.map(drop)
}

#[tokio::test]
async fn a_command_keeps_its_status_when_nobody_reads_it() -> Outcome {
    let answer = shell(&Project::declaring(&beside_a_worker(web()))?, "yes | head -n 100000; exit 3").stdout(unread()?).within(WITHIN).await?;
    assert_eq!(answer.status.code(), Some(3), "{answer:?}");
    Ok(())
}

// --- [ENVIRONMENT]

#[tokio::test]
async fn a_command_runs_in_the_folder_of_its_app_with_the_settings_of_that_app_and_of_no_other() -> Outcome {
    let web = web().files("/etc/web/key", secret("KEY_OF_A_FILE")).processes("web", Process::new().port(8080));
    let web = web.processes("work", Process::new().entry(["true"]).run(ProcessRun::release()));
    let production = environment("production")
        .telemetry(telemetry("https://collector.example.org").headers("authorization", "PRODUCTION_HEADER"))
        .daemons(daemon("sync", "/bin/sh").env("TOKEN", secret("PRODUCTION_TOKEN")));
    let project = Project::declaring(&beside_a_worker(web).environments(production))?;
    let (raw, folder) = (OsStr::from_bytes(b"value-\xff-raw"), fs_err::canonicalize(project.path("web"))?);
    let withheld = [SECRET, "ZIRBANA_APP_WORKER__TOKEN", "OTEL_EXPORTER_OTLP_ENDPOINT", "OTEL_EXPORTER_OTLP_PROTOCOL", "PRODUCTION_HEADER", "PRODUCTION_TOKEN"];
    let inherited = [("OTEL_SERVICE_NAME", "worker"), ("EDITOR", "vi"), ("PORT", "3000")];
    let mut command = project.engine(&["exec", "app:web", "--", "env"]);
    command.current_dir(project.path("worker")).env("PWD", project.folder.path()).envs(withheld.map(|name| (name, "other"))).envs(inherited).env(SECRET, raw);
    let output = command.within(WITHIN).await?;
    let given = [
        ("PWD", folder.as_os_str()),
        ("PORT", OsStr::new("8080")),
        ("ZIRBANA_LOG_LEVEL", OsStr::new("info")),
        ("ZIRBANA_STRIPE_KEY", raw),
        ("OTEL_SERVICE_NAME", OsStr::new("web")),
        ("EDITOR", OsStr::new("vi")),
    ];
    let expected = iter::chain(given.map(|(name, value)| (name, Some(value))), withheld.map(|name| (name, None))).collect::<Vec<_>>();
    let received = expected.iter().map(|&(name, _)| (name, variable(&output.stdout, name))).collect::<Vec<_>>();
    assert_eq!((output.status.success(), received), (true, expected), "{output:?}");
    Ok(())
}

#[rstest]
#[case::no_process_serves(app("web", node("./web")).processes("work", Process::new().entry(["true"])))]
#[case::two_processes_serve(app("web", node("./web")).processes("web", Process::new().port(8080)).processes("admin", Process::new().port(9090)))]
#[tokio::test]
async fn a_command_keeps_the_port_of_its_caller_unless_one_process_serves(#[case] web: App) -> Outcome {
    let printed = Project::declaring(&backend("tools").apps(web))?.engine(&["exec", "app:web", "--", "printenv", "PORT"]).env("PORT", "3000").text().await?;
    assert_eq!(printed, "3000\n");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_command_that_cannot_get_its_settings_never_starts(#[values("app:web", "app:ghost")] app: &str) -> Outcome {
    let project = Project::declaring(&beside_a_worker(web()))?;
    let started = project.path("started");
    let refusal = project.engine(&["exec", app, "--", "touch"]).arg(&started).refused(ExitCode::DataErr).await?;
    assert!(!fs_err::exists(started)?, "{refusal}");
    Ok(())
}

// --- [DEPENDENCIES]

#[tokio::test]
async fn a_command_without_services_starts_beside_a_run_that_begins_or_holds_the_checkout() -> Outcome {
    let project = Project::declaring(&beside_a_worker(web()))?;
    project.write("web/package.json", "{}")?;
    let beginning = LockFile::new(project.place(Location::CheckoutLock { project: &project.checkout()?.name })).lock(Access::Exclusive)?;
    assert_eq!(shell(&project, "echo started").text().await?, "started\n", "before the run has registered its claim");
    drop(beginning);
    project.engine(&["generate"]).text().await?;
    let _claim = project.claim(LOCAL).await?;
    assert_eq!(shell(&project, "echo started").text().await?, "started\n", "beside the claim of the run");
    Ok(())
}
