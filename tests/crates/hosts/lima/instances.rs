use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::env;
use std::io::ErrorKind;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::id;
use std::time::SystemTime;

use rstest::rstest;
use serde_json::Map;
use tempfile::TempDir;
use zirbana_filesystem::replace;
use zirbana_lima::configuration::Provision;
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Configuration, Lima, LimaError};
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug)]
enum Socket {
    Missing,
    Listening,
    Refusing,
}

const LIMACTL: &str = r#"
case "$refused" in *" $1 "*) echo "$1 refused" >&2; exit 19 ;; esac
machine="$LIMA_HOME/linux"
case "$*" in
    "start "*" -") mkdir -p "$LIMA_HOME" && mkdir "$machine" && cat >"$machine/lima.yaml" && : >"$machine/disk" && echo "$PPID" >"$machine/ha.pid" || exit 1 ;;
    "start "* | "restart "*) echo "$PPID" >"$machine/ha.pid" ;;
    "stop "*) rm "$machine/ha.pid" ;;
    "edit "*) test ! -e "$machine/ha.pid" || { echo "edit needs a stopped machine" >&2; exit 1; } ;;
    "list "*) test -e "$machine/ha.pid" && printf '["Running",%s]\n' "$PPID" || echo '["Stopped",0]' ;;
esac
echo '{"status":{"running":true}}' >"$machine/ha.stdout.log"
"#;

fn runner(home: &Path, script: &str) -> Result<Lima, Box<dyn Error>> {
    let program = home.join("limactl");
    replace(&program, 0o755, format!("#!/bin/sh\n{script}").as_bytes())?;
    Ok(Lima::new(program, home.join("machines"), &env::var_os("PATH").ok_or("a shell needs a search path")?)?)
}

fn lima(home: &Path, refused: &str) -> Result<Lima, Box<dyn Error>> { runner(home, &format!("refused=' {refused} '\n{LIMACTL}")) }

fn listing(home: &Path, listed: &str) -> Result<Lima, Box<dyn Error>> {
    let machine = home.join("machines/linux");
    fs_err::create_dir_all(&machine)?;
    fs_err::write(machine.join("lima.yaml"), "cpus: 3\n")?;
    runner(home, &format!("printf '%s\\n' '{listed}'\n"))
}

async fn status(lima: &Lima) -> Result<Option<Status>, Box<dyn Error>> {
    match lima.instance("linux").await {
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
    assert_matches!(lima.apply(&name, &Configuration::default(), &Change::Create).await, Err(LimaError::SocketPath { instance, .. }) if instance == name, "direct creation");
    assert!(fs_err::metadata(&machine)?.is_dir(), "the empty machine directory was removed");
    Ok(())
}

#[tokio::test]
async fn discovery_distinguishes_a_created_machine_from_a_missing_disk_or_executable() -> Result<(), Box<dyn Error>> {
    let home = tempfile::Builder::new().prefix("a=b").tempdir_in("/tmp")?;
    let lima = lima(home.path(), "")?;
    let wanted = Configuration { cpus: NonZero::new(3), provision: vec![Provision::System { script: "echo 'null: on'\n".to_owned() }], ..Configuration::default() };
    lima.apply("linux", &wanted, &Change::Create).await?;
    assert_eq!(wanted.change(lima.instance("linux").await?.as_ref()), Change::Unchanged, "the configuration read back from Lima");
    lima.stop("linux").await?;
    assert_eq!(status(&lima).await?, Some(Status::Stopped), "stopped guest with its disk");
    fs_err::remove_file(home.path().join("machines/linux/disk"))?;
    assert_eq!(status(&lima).await?, Some(Status::Uninitialized), "removed guest disk");
    let executable = home.path().join("limactl");
    fs_err::remove_file(&executable)?;
    assert_matches!(lima.instance("linux").await, Err(LimaError::NotInstalled { program }) if program == executable, "removed limactl");
    Ok(())
}

#[rstest]
#[case::before_reading_the_template(None, "start")]
#[case::restarting(Some(Status::Running), "restart")]
#[case::editing(Some(Status::Stopped), "edit")]
#[case::starting_after_edit(Some(Status::Stopped), "start")]
#[tokio::test]
async fn a_refused_change_preserves_the_guest_and_reports_the_command_status(#[case] before: Option<Status>, #[case] refused: &str) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let willing = lima(home.path(), "")?;
    let create = async { willing.apply("linux", &Configuration::default(), &Change::Create).await };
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
    let change = wanted.change(willing.instance("linux").await?.as_ref());
    let outcome = lima(home.path(), refused)?.apply("linux", &wanted, &change).await;
    assert_matches!(outcome, Err(LimaError::Command(CommandError { status: ExitStatus::Exited(19), .. })), "{refused} from {before:?}");
    assert_eq!(willing.instance("linux").await?.map(|held| held.status), before, "{refused}");
    Ok(())
}

// --- [DISCOVERY]

#[rstest]
#[case::malformed_status("[Stopped,0]")]
#[case::pid_overflow(r#"["Stopped",2147483648]"#)]
#[tokio::test]
async fn a_malformed_listing_cannot_authorize_a_start(#[case] reply: &str) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), reply)?;
    assert_matches!(lima.instance("linux").await, Err(LimaError::Listing { .. }), "{reply}");
    Ok(())
}

#[tokio::test]
async fn an_unreadable_pid_file_propagates_the_filesystem_error() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), r#"["Stopped",0]"#)?;
    fs_err::create_dir(home.path().join("machines/linux/ha.pid"))?;
    assert_matches!(lima.instance("linux").await, Err(LimaError::Io(source)) if source.kind() == ErrorKind::IsADirectory, "a directory replaced the PID file");
    Ok(())
}

#[rstest]
#[case::started(id(), id(), r#"{"status":{"running":true}}"#, Some(Status::Running))]
#[case::degraded(id(), id(), r#"{"status":{"running":true,"degraded":true}}"#, Some(Status::Degraded))]
#[case::exiting(id(), id(), r#"{"status":{"running":true,"exiting":true}}"#, None)]
#[case::scripts_still_run(id(), id(), r#"{"status":{"sshLocalPort":22}}"#, None)]
#[case::agent_changed_during_discovery(id() + 1, id(), r#"{"status":{"running":true,"degraded":true}}"#, None)]
#[case::agent_exited_after_listing(i32::MAX.cast_unsigned(), i32::MAX.cast_unsigned(), r#"{"status":{"running":true}}"#, None)]
#[tokio::test]
async fn only_the_listed_agent_can_finish_startup(#[case] listed: u32, #[case] pid: u32, #[case] event: &str, #[case] want: Option<Status>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), &format!(r#"["Running",{listed}]"#))?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("ha.stdout.log"), format!("{{}}\n{event}\n"))?;
    fs_err::write(machine.join("ha.pid"), pid.to_string())?;
    assert_eq!(status(&lima).await?, want, "agent {pid}, event {event}");
    Ok(())
}

#[rstest]
#[case::agent_is_starting("Broken", id(), Some(id()), Socket::Listening, None)]
#[case::agent_has_no_socket_yet("Broken", id(), Some(id()), Socket::Missing, None)]
#[case::agent_has_an_old_socket("Broken", id(), Some(id()), Socket::Refusing, None)]
#[case::dead_agent("Broken", i32::MAX.cast_unsigned(), Some(i32::MAX.cast_unsigned()), Socket::Refusing, Some(Status::Stopped))]
#[case::replaced_agent("Broken", id(), Some(i32::MAX.cast_unsigned()), Socket::Refusing, None)]
#[case::killed_agent("Broken", 0, None, Socket::Missing, Some(Status::Stopped))]
#[case::new_pid("Stopped", 0, Some(id()), Socket::Missing, None)]
#[case::invalid_pid("Stopped", 0, Some(0), Socket::Missing, None)]
#[case::dead_pid("Stopped", 0, Some(i32::MAX.cast_unsigned()), Socket::Missing, Some(Status::Stopped))]
#[case::new_listener("Broken", 0, None, Socket::Listening, None)]
#[case::new_listener_after_stop("Stopped", 0, None, Socket::Listening, None)]
#[case::old_socket("Stopped", 0, None, Socket::Refusing, Some(Status::Stopped))]
#[tokio::test]
async fn a_stale_listing_cannot_offer_to_edit_a_starting_machine(
    #[case] reported: &str,
    #[case] listed: u32,
    #[case] pid: Option<u32>,
    #[case] socket: Socket,
    #[case] want: Option<Status>,
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), &format!(r#"["{reported}",{listed}]"#))?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("image"), [])?;
    pid.map(|held| fs_err::write(machine.join("ha.pid"), held.to_string())).transpose()?;
    let listening = || UnixListener::bind(machine.join("ha.sock"));
    let _listener = match socket {
        Socket::Listening => Some(listening()?),
        Socket::Refusing => {
            drop(listening()?);
            None
        }
        Socket::Missing => None,
    };
    assert_eq!(status(&lima).await?, want, "{listed}, recorded {pid:?}, {socket:?}");
    Ok(())
}

#[rstest]
#[case::broken("Broken", Some(Status::Stopped))]
#[case::stale_startup_event("Running", None)]
#[tokio::test]
async fn a_reused_pid_cannot_establish_that_the_agent_is_running(#[case] reported: &str, #[case] want: Option<Status>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let pid = id();
    let lima = listing(home.path(), &format!(r#"["{reported}",{pid}]"#))?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("disk"), [])?;
    fs_err::write(machine.join("ha.stdout.log"), r#"{"status":{"running":true}}"#)?;
    fs_err::write(machine.join("ha.pid"), pid.to_string())?;
    fs_err::File::open(machine.join("ha.pid"))?.file().set_modified(SystemTime::UNIX_EPOCH)?;
    drop(UnixListener::bind(machine.join("ha.sock"))?);
    assert_eq!(status(&lima).await?, want, "the PID file predates process {pid}");
    Ok(())
}

// --- [INTERRUPTIONS]

#[tokio::test]
async fn creation_resumes_after_interruption_before_the_template_was_written() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima(home.path(), "")?;
    fs_err::create_dir_all(home.path().join("machines/linux"))?;
    let wanted = Configuration::default();
    lima.apply("linux", &wanted, &wanted.change(lima.instance("linux").await?.as_ref())).await?;
    assert_eq!(lima.instance("linux").await?.map(|held| held.status), Some(Status::Running), "resuming creation in an empty instance directory");
    Ok(())
}

#[tokio::test]
async fn losing_the_template_does_not_offer_to_create_over_a_guest_disk() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima(home.path(), "")?;
    lima.apply("linux", &Configuration::default(), &Change::Create).await?;
    lima.stop("linux").await?;
    fs_err::remove_file(home.path().join("machines/linux/lima.yaml"))?;
    assert_matches!(lima.instance("linux").await, Err(LimaError::Io(source)) if source.kind() == ErrorKind::NotFound, "missing template beside the guest disk");
    Ok(())
}

#[tokio::test]
async fn a_template_written_after_the_agent_started_restarts_the_machine() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let pid = id();
    let lima = listing(home.path(), &format!(r#"["Running",{pid}]"#))?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("ha.pid"), pid.to_string())?;
    let started = fs_err::metadata(machine.join("ha.pid"))?.modified()?;
    fs_err::write(machine.join("ha.stdout.log"), r#"{"status":{"running":true}}"#)?;
    fs_err::write(machine.join("lima.yaml"), serde_json::Value::Object(Configuration::default().template()).to_string())?;
    fs_err::File::open(machine.join("lima.yaml"))?.file().set_modified(started + Duration::from_secs(1))?;
    let held = lima.instance("linux").await?;
    assert_eq!((held.as_ref().map(|held| held.status), Configuration::default().change(held.as_ref())), (Some(Status::Outdated), Change::Restart(Map::new())), "a newer template");
    Ok(())
}
