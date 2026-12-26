use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::env;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::SystemTime;

use proptest::test_runner::{Config, TestCaseError};
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use serde_json::Map;
use tempfile::TempDir;
use tokio::runtime::Builder;
use zirbana_filesystem::replace;
use zirbana_lima::configuration::Provision;
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Configuration, Lima, LimaError};

use crate::configuration::configuration;

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMACTL: &str = r#"
case "$refused" in *" $1 "*) echo "$1 refused" >&2; exit 19 ;; esac
machine="$LIMA_HOME/linux"
case "$*" in
    "start "*" -") mkdir -p "$machine" && cat >"$machine/lima.yaml" && : >"$machine/disk" && : >"$machine/ha.pid" ;;
    "start "* | "restart "*) : >"$machine/ha.pid" ;;
    "stop "*) rm "$machine/ha.pid" ;;
    "edit "*) test ! -e "$machine/ha.pid" || { echo "edit needs a stopped machine" >&2; exit 1; } ;;
    "list "*) test -e "$machine/ha.pid" && echo '["Running",7]' || echo '["Stopped",0]' ;;
esac
echo '{"status":{"running":true}}' >"$machine/ha.stdout.log"
"#;

fn lima(home: &Path, refused: &str) -> Result<Lima, Box<dyn Error>> {
    let program = home.join("limactl");
    replace(&program, 0o755, format!("#!/bin/sh\nrefused=' {refused} '\n{LIMACTL}").as_bytes())?;
    Ok(Lima::new(program, home.join("machines"), &env::var_os("PATH").ok_or("a shell needs a search path")?)?)
}

fn listing(home: &Path, listed: &str) -> Result<Lima, Box<dyn Error>> {
    fs_err::create_dir_all(home.join("machines/linux"))?;
    let lima = lima(home, "")?;
    replace(&home.join("limactl"), 0o755, format!("#!/bin/sh\nprintf '%s\\n' '{listed}'\n").as_bytes())?;
    Ok(lima)
}

fn answer(refusal: LimaError) -> String { if let LimaError::Command(source) = refusal { source.diagnostic } else { refusal.to_string() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config::with_cases(24))]
fn a_machine_made_from_a_configuration_needs_no_change_until_its_disk_or_lima_is_gone(#[strategy = configuration()] wanted: Configuration) {
    let made = async {
        let home = TempDir::with_prefix("a=b")?;
        let lima = lima(home.path(), "")?;
        lima.apply("linux", &wanted, &wanted.change(lima.instance("linux").await?.as_ref())).await?;
        let change = wanted.change(lima.instance("linux").await?.as_ref());
        lima.stop("linux").await?;
        fs_err::remove_file(home.path().join("machines/linux/disk"))?;
        let status = lima.instance("linux").await?.map(|held| held.status);
        fs_err::remove_file(home.path().join("limactl"))?;
        assert_matches!(lima.instance("linux").await, Err(LimaError::NotInstalled { program }) if program == home.path().join("limactl"));
        Ok::<_, Box<dyn Error>>((change, status))
    };
    let made = Builder::new_current_thread().enable_all().build()?.block_on(made).map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(made, (Change::Unchanged, Some(Status::Uninitialized)));
}

#[rstest]
#[case::nothing(Some(true), "", None, Some(Status::Running))]
#[case::a_creation_before_it_read_the_configuration(None, "start", Some("start refused"), None)]
#[case::an_edit(Some(true), "restart", Some("restart refused"), Some(Status::Running))]
#[case::an_edit_of_a_stopped_machine(Some(false), "edit", Some("edit refused"), Some(Status::Stopped))]
#[case::the_start_after_an_edit(Some(false), "start", Some("start refused"), Some(Status::Stopped))]
#[tokio::test]
async fn a_machine_that_ran_runs_and_limas_words_are_told_when_lima_refuses(
    #[case] was_running: Option<bool>,
    #[case] refused: &str,
    #[case] want: Option<&str>,
    #[case] ended: Option<Status>,
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let willing = lima(home.path(), "")?;
    if let Some(is_running) = was_running {
        willing.apply("linux", &Configuration::default(), &Change::Create).await?;
        if !is_running {
            willing.stop("linux").await?;
        }
    }
    let script = "x".repeat(if was_running.is_some() { 1 } else { 1 << 20 });
    let wanted = Configuration { cpus: NonZero::new(3), provision: vec![Provision::System { script }], ..Configuration::default() };
    let change = wanted.change(willing.instance("linux").await?.as_ref());
    let outcome = lima(home.path(), refused)?.apply("linux", &wanted, &change).await;
    lima(home.path(), "")?;
    let held = willing.instance("linux").await?.map(|held| held.status);
    assert_eq!((outcome.err().map(answer).as_deref(), held), (want, ended));
    Ok(())
}

#[rstest]
#[case::started(r#"["Running",7]"#, &["ha.pid", "disk"], r#"{"status":{"running":true}}"#, Some(Status::Running))]
#[case::degraded(r#"["Running",7]"#, &["ha.pid", "disk"], r#"{"status":{"running":true,"degraded":true}}"#, Some(Status::Degraded))]
#[case::exiting(r#"["Running",7]"#, &["ha.pid", "disk"], r#"{"status":{"running":true,"exiting":true}}"#, None)]
#[case::scripts_still_run(r#"["Running",7]"#, &["ha.pid", "disk"], r#"{"status":{"sshLocalPort":22}}"#, None)]
#[case::agent_boots_without_its_machine(r#"["Broken",7]"#, &["ha.pid", "disk", "listening"], "", None)]
#[case::agent_has_no_socket_yet(r#"["Broken",7]"#, &["ha.pid", "disk"], "", None)]
#[case::process_id_of_a_dead_agent_was_reused(r#"["Broken",7]"#, &["ha.pid", "disk", "refusing"], "", Some(Status::Stopped))]
#[case::agent_was_killed(r#"["Broken",0]"#, &["disk"], "", Some(Status::Stopped))]
#[case::image_was_copied(r#"["Stopped",0]"#, &["image"], "", Some(Status::Stopped))]
#[case::download_failed(r#"["Stopped",0]"#, &[], "", Some(Status::Uninitialized))]
#[tokio::test]
async fn a_status_follows_the_agent_and_the_files_lima_keeps_and_a_busy_machine_is_refused(
    #[case] listed: &str,
    #[case] files: &[&str],
    #[case] event: &str,
    #[case] want: Option<Status>,
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), listed)?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("lima.yaml"), "cpus: 3\n")?;
    fs_err::write(machine.join("ha.stdout.log"), format!("{{}}\n{event}\n"))?;
    files.iter().filter(|file| !matches!(**file, "listening" | "refusing")).try_for_each(|file| fs_err::write(machine.join(file), "7\n"))?;
    let listener = files.iter().any(|file| matches!(*file, "listening" | "refusing")).then(|| UnixListener::bind(machine.join("ha.sock"))).transpose()?;
    let _listening = listener.filter(|_| files.contains(&"listening"));
    let status = match lima.instance("linux").await {
        Err(LimaError::Busy { instance }) if instance == "linux" => None,
        held => Some(held?.ok_or("the machine is absent")?.status),
    };
    assert_eq!(status, want, "{listed} {files:?}");
    Ok(())
}

#[tokio::test]
async fn a_template_written_after_the_agent_started_restarts_the_machine() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = listing(home.path(), r#"["Running",7]"#)?;
    let machine = home.path().join("machines/linux");
    fs_err::write(machine.join("ha.pid"), "7")?;
    fs_err::File::open(machine.join("ha.pid"))?.file().set_modified(SystemTime::UNIX_EPOCH)?;
    fs_err::write(machine.join("ha.stdout.log"), r#"{"status":{"running":true}}"#)?;
    fs_err::write(machine.join("lima.yaml"), serde_json::Value::Object(Configuration::default().template()).to_string())?;
    let held = lima.instance("linux").await?;
    assert_eq!(held.as_ref().map(|held| held.status), Some(Status::Outdated));
    assert_eq!(Configuration::default().change(held.as_ref()), Change::Restart(Map::new()));
    Ok(())
}
