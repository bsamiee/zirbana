use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::env;
use std::io::ErrorKind;
use std::os::unix::net::UnixListener;
use std::path::Path;

use rstest::rstest;
use serde_json::Map;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_filesystem::replace;
use zirbana_lima::configuration::{Allocation, Provision};
use zirbana_lima::instances::{Requirement, RequirementState, Status};
use zirbana_lima::{Change, Configuration, Lima, LimaError};
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug)]
enum Socket {
    Missing,
    Listening,
    Refusing,
}

const RUNNING: &str = r#"{"status":{"running":true}}"#;

const LIMACTL: &str = r#"
case "$refused" in *" $1 "*) echo "$1 refused" >&2; exit 19 ;; esac
machine="$LIMA_HOME/linux"
case "$*" in
    "template copy "*) cat ;;
    "create "*" -") mkdir -p "$LIMA_HOME" && mkdir "$machine" && cat >"$machine/lima.yaml" ;;
    "start "* | "restart "*) : >"$machine/ha.pid" && echo "$running" >"$machine/ha.stdout.log" ;;
    "stop "*) rm "$machine/ha.pid" ;;
    "edit "*) test ! -e "$machine/ha.pid" || { echo "edit needs a stopped machine" >&2; exit 1; } ;;
    "list "*) test -e "$machine/ha.pid" && echo '{"status":"Running","hostAgentPID":7}' || echo '{"status":"Stopped"}' ;;
esac
"#;

fn runner(home: &Path, script: &str) -> Result<Lima, Box<dyn Error>> {
    let program = home.join("limactl");
    replace(&program, Some(0o755), format!("#!/bin/sh\n{script}").as_bytes())?;
    Ok(Lima::new(program, home.join("machines"), &env::var_os("PATH").ok_or("a shell needs a search path")?)?)
}

fn lima(home: &Path, refused: &str) -> Result<Lima, Box<dyn Error>> { runner(home, &format!("refused=' {refused} ' running='{RUNNING}'\n{LIMACTL}")) }

fn listing(home: &Path, listed: &str) -> Result<Lima, Box<dyn Error>> {
    let machine = home.join("machines/linux");
    fs_err::create_dir_all(&machine)?;
    fs_err::write(machine.join("lima.yaml"), "cpus: 3\n")?;
    runner(home, &format!("printf '%s\\n' '{listed}'\n"))
}

async fn status(lima: &Lima) -> Result<Option<Status>, Box<dyn Error>> {
    match lima.instance("linux", Duration::ZERO).await {
        Err(LimaError::Busy { .. }) => Ok(None),
        held => Ok(Some(held?.ok_or("the machine is absent")?.status)),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[tokio::test]
async fn creation_refuses_an_unusable_socket_before_removing_an_empty_machine_directory() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima(home.path(), "")?;
    let name = "é".repeat(64);
    let machine = home.path().join("machines").join(&name);
    fs_err::create_dir_all(&machine)?;
    assert_matches!(lima.apply(&name, &Change::Create(Map::new()), |_| {}).await, Err(LimaError::SocketPath { instance, .. }) if instance == name, "direct creation");
    assert!(fs_err::metadata(&machine)?.is_dir(), "the empty machine directory was removed");
    Ok(())
}

#[tokio::test]
async fn discovery_distinguishes_a_stopped_machine_from_a_missing_executable() -> Result<(), Box<dyn Error>> {
    let home = tempfile::Builder::new().prefix("a=b").tempdir_in("/tmp")?;
    let lima = lima(home.path(), "")?;
    let wanted = Configuration { cpus: NonZero::new(3), provision: vec![Provision::System { script: "echo 'null: on'\n".to_owned() }], ..Configuration::default() };
    lima.apply("linux", &lima.change(&wanted, None).await?, |_| {}).await?;
    assert_eq!(lima.change(&wanted, lima.instance("linux", Duration::ZERO).await?.as_ref()).await?, Change::Unchanged, "the configuration read back from Lima");
    lima.stop("linux").await?;
    assert_eq!(status(&lima).await?, Some(Status::Stopped), "stopped guest");
    let executable = home.path().join("limactl");
    fs_err::remove_file(&executable)?;
    assert_matches!(lima.instance("linux", Duration::ZERO).await, Err(LimaError::NotInstalled { program }) if program == executable, "removed limactl");
    Ok(())
}

#[rstest]
#[case::before_reading_the_template(None, "create")]
#[case::starting_a_new_machine(None, "start")]
#[case::restarting(Some(Status::Running), "restart")]
#[case::editing(Some(Status::Stopped), "edit")]
#[case::starting_after_edit(Some(Status::Stopped), "start")]
#[tokio::test]
async fn a_refused_change_preserves_the_guest_and_reports_the_command_status(#[case] before: Option<Status>, #[case] refused: &str) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let willing = lima(home.path(), "")?;
    let create = async { willing.apply("linux", &Change::Create(Map::new()), |_| {}).await };
    let script = before.map_or_else(|| "x".repeat(1 << 20), |_| String::new());
    match before {
        None => (),
        Some(Status::Stopped) => {
            create.await?;
            willing.stop("linux").await?;
        }
        Some(_) => create.await?,
    }
    let wanted = Configuration { cpus: NonZero::new(3), provision: vec![Provision::System { script }], ..Configuration::default() };
    let change = willing.change(&wanted, willing.instance("linux", Duration::ZERO).await?.as_ref()).await?;
    let outcome = lima(home.path(), refused)?.apply("linux", &change, |_| {}).await;
    assert_matches!(outcome, Err(LimaError::Command(CommandError { status: ExitStatus::Exited(19), .. })), "{refused} from {before:?}");
    let after = before.or((refused == "start").then_some(Status::Stopped));
    assert_eq!(willing.instance("linux", Duration::ZERO).await?.map(|held| held.status), after, "{refused}");
    Ok(())
}

#[tokio::test]
async fn startup_progress_reaches_the_caller_while_the_machine_starts() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let script = r#"
        case "$1" in
            watch)
                echo '{"instance":"linux","event":{"status":{}}}'
                echo '{"instance":"linux","event":{"status":{"requirementProgress":{"step":2,"total":5,"description":"Boot scripts","done":true}}}}'
                exec sleep 60 ;;
            start) while test ! -e "$LIMA_HOME/seen"; do sleep 0.01; done ;;
        esac"#;
    let lima = runner(home.path(), script)?;
    let machines = home.path().join("machines");
    fs_err::create_dir(&machines)?;
    let mut seen = Vec::new();
    let progress = |requirement| {
        seen.push(requirement);
        drop(fs_err::write(machines.join("seen"), []));
    };
    timeout(Duration::from_secs(10), lima.apply("linux", &Change::Start, progress)).await??;
    assert_eq!(seen, [Requirement { step: 2, total: 5, description: "Boot scripts".to_owned(), state: RequirementState::Done }]);
    Ok(())
}

// --- [DISCOVERY]

#[rstest]
#[case::malformed("Stopped")]
#[case::status_of_another_type(r#"{"status":0}"#)]
#[tokio::test]
async fn a_malformed_listing_cannot_authorize_a_start(#[case] reply: &str) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), reply)?;
    assert_matches!(lima.instance("linux", Duration::ZERO).await, Err(LimaError::Listing { .. }), "{reply}");
    Ok(())
}

#[rstest]
#[case::started(RUNNING, Some(Status::Running))]
#[case::degraded(r#"{"status":{"running":true,"degraded":true}}"#, Some(Status::Degraded))]
#[case::exiting(r#"{"status":{"exiting":true}}"#, None)]
#[case::scripts_still_run(r#"{"status":{"sshLocalPort":22}}"#, None)]
#[case::event_is_being_written(r#"{"status":{"runn"#, None)]
#[tokio::test]
async fn a_machine_runs_once_its_agent_says_so(#[case] event: &str, #[case] want: Option<Status>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), r#"{"status":"Running","hostAgentPID":7}"#)?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("ha.pid"), "7")?;
    fs_err::write(machine.join("ha.stdout.log"), format!("{}{event}\n", "{}\n".repeat(1 << 15)))?;
    assert_eq!(status(&lima).await?, want, "{event}");
    Ok(())
}

#[rstest]
#[case::agent_has_no_socket_yet(7, "", Socket::Missing, None)]
#[case::agent_starts_beside_an_old_socket(7, "", Socket::Refusing, None)]
#[case::agent_answers_without_its_driver(7, RUNNING, Socket::Listening, None)]
#[case::pid_of_a_dead_agent_was_reused(7, RUNNING, Socket::Refusing, Some(Status::Stopped))]
#[case::driver_outlived_its_agent(0, RUNNING, Socket::Missing, Some(Status::Stopped))]
#[tokio::test]
async fn a_broken_machine_is_started_only_when_its_agent_is_gone(#[case] agent: u32, #[case] events: &str, #[case] socket: Socket, #[case] want: Option<Status>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), &format!(r#"{{"status":"Broken","hostAgentPID":{agent},"errors":["host agent is unreachable"]}}"#))?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("ha.stdout.log"), events)?;
    let listening = || UnixListener::bind(machine.join("ha.sock"));
    let _listener = match socket {
        Socket::Listening => Some(listening()?),
        Socket::Refusing => {
            drop(listening()?);
            None
        }
        Socket::Missing => None,
    };
    assert_eq!(status(&lima).await?, want, "agent {agent}, {events:?}, {socket:?}");
    Ok(())
}

#[tokio::test]
async fn sizes_nobody_states_are_those_lima_names_for_this_computer() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = runner(home.path(), r#"test "$*" = info && echo '{"defaultTemplate":{"cpus":3,"memory":"3.5GiB"}}'"#)?;
    let Allocation { cpus, memory } = lima.defaults().await?;
    assert_eq!((cpus.get(), memory.get()), (3, 7 << 29));
    Ok(())
}

// --- [INTERRUPTIONS]

#[tokio::test]
async fn creation_resumes_after_interruption_before_the_template_was_written() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima(home.path(), "")?;
    fs_err::create_dir_all(home.path().join("machines/linux"))?;
    let change = lima.change(&Configuration::default(), lima.instance("linux", Duration::ZERO).await?.as_ref()).await?;
    lima.apply("linux", &change, |_| {}).await?;
    assert_eq!(lima.instance("linux", Duration::ZERO).await?.map(|held| held.status), Some(Status::Running), "resuming creation in an empty instance directory");
    Ok(())
}

#[tokio::test]
async fn losing_the_template_does_not_offer_to_create_over_a_guest_disk() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima(home.path(), "")?;
    lima.apply("linux", &Change::Create(Map::new()), |_| {}).await?;
    lima.stop("linux").await?;
    fs_err::remove_file(home.path().join("machines/linux/lima.yaml"))?;
    assert_matches!(lima.instance("linux", Duration::ZERO).await, Err(LimaError::Io(source)) if source.kind() == ErrorKind::NotFound, "missing template beside the guest disk");
    Ok(())
}

#[tokio::test]
async fn a_busy_machine_is_asked_again_until_it_settles() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let settling = r#"{"status":"Broken","hostAgentPID":7,"errors":["host agent is running but driver is not"]}"#;
    listing(home.path(), settling)?;
    let lima = runner(home.path(), &format!(r#"mv "$LIMA_HOME/asked" "$LIMA_HOME/again" 2>/dev/null && echo '{{"status":"Stopped"}}' || {{ : >"$LIMA_HOME/asked"; echo '{settling}'; }}"#))?;
    assert_matches!(lima.instance("linux", Duration::ZERO).await, Err(LimaError::Busy { errors, .. }) if errors.len() == 1, "one question");
    fs_err::remove_file(home.path().join("machines/asked"))?;
    assert_eq!(lima.instance("linux", Duration::from_secs(10)).await?.map(|held| held.status), Some(Status::Stopped), "asked twice");
    Ok(())
}

#[tokio::test]
async fn a_template_written_after_the_agent_started_restarts_the_machine() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), r#"{"status":"Running","hostAgentPID":7}"#)?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("ha.pid"), "7")?;
    let started = fs_err::metadata(machine.join("ha.pid"))?.modified()?;
    fs_err::write(machine.join("ha.stdout.log"), RUNNING)?;
    fs_err::write(machine.join("lima.yaml"), serde_json::Value::Object(Configuration::default().template()).to_string())?;
    fs_err::File::open(machine.join("lima.yaml"))?.file().set_modified(started + Duration::from_secs(1))?;
    let instance = lima.instance("linux", Duration::ZERO).await?.ok_or("the machine is absent")?;
    assert_eq!((instance.status, instance.change(Configuration::default().template())), (Status::Outdated, Change::Restart(Map::new())), "a newer template");
    Ok(())
}
