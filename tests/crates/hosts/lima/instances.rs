use core::assert_matches;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::SystemTime;

use rstest::rstest;
use serde_json::{Map, json};
use tempfile::TempDir;
use tokio::time;
use zirbana_lima::configuration::Provision;
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Configuration, Lima, LimaError};
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [FIXTURES] ------------------------------------------------------------------------

const INSTANCE: &str = "zirbana";
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

fn lima(home: &Path, path: &OsStr) -> Result<Lima, LimaError> { Lima::new(home.join("bin/limactl"), home.join("lima"), path) }

fn lima_runner(home: &Path, script: &str) -> Result<Lima, Box<dyn core::error::Error>> {
    let runner = home.join("bin/limactl");
    fs_err::create_dir_all(home.join("lima").join(INSTANCE))?;
    fs_err::create_dir_all(home.join("bin"))?;
    fs_err::write(&runner, format!("#!/bin/sh\nprintf '%s\\000' \"$@\" '' >> \"$LIMA_HOME/calls\"\n{script}\n"))?;
    fs_err::set_permissions(&runner, Permissions::from_mode(0o755))?;
    Ok(lima(home, &std::env::var_os("PATH").ok_or("the shell needs a search path")?)?)
}

async fn calls(home: &Path) -> io::Result<Vec<String>> { Ok(fs_err::tokio::read_to_string(home.join("lima/calls")).await?.split_terminator("\0\0").map(str::to_owned).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn observing_a_home_without_an_instance_leaves_it_untouched() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    assert_eq!(lima(home.path(), PATH.as_ref())?.instance(INSTANCE).await?, None);
    assert_matches!(fs_err::read_dir(home.path())?.next(), None);
    Ok(())
}

#[tokio::test]
async fn observing_an_existing_instance_without_its_runner_reports_both_paths() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let machine = home.path().join("lima").join(INSTANCE);
    fs_err::tokio::create_dir_all(&machine).await?;
    let evidence = machine.join("lima.yaml");
    fs_err::tokio::write(&evidence, "cpus: 3\n").await?;
    let alternative = home.path().join("elsewhere");
    fs_err::create_dir(&alternative)?;
    let alternative_runner = alternative.join("limactl");
    fs_err::write(&alternative_runner, "#!/bin/sh\nprintf '%s\\n' 'unexpected runner'\n")?;
    fs_err::set_permissions(&alternative_runner, Permissions::from_mode(0o755))?;
    let observation = lima(home.path(), alternative.as_os_str())?.instance(INSTANCE).await;
    assert_matches!(observation, Err(LimaError::NotInstalled { program }) if program == home.path().join("bin/limactl"));
    assert_eq!(fs_err::tokio::read_to_string(&evidence).await?, "cpus: 3\n");
    assert!(!fs_err::tokio::try_exists(home.path().join("bin")).await?);
    Ok(())
}

#[rstest]
#[case::started(r#"["Running",7]"#, &["ha.pid", "disk"], r#"{"status":{"running":true}}"#, Status::Running)]
#[case::scripts_still_run(r#"["Running",7]"#, &["ha.pid", "disk"], r#"{"status":{"sshLocalPort":22}}"#, Status::Busy)]
#[case::agent_boots_without_its_machine(r#"["Broken",7]"#, &["ha.pid", "disk", "listening"], "", Status::Busy)]
#[case::agent_has_no_socket_yet(r#"["Broken",7]"#, &["ha.pid", "disk"], "", Status::Busy)]
#[case::process_id_of_a_dead_agent_was_reused(r#"["Broken",7]"#, &["ha.pid", "disk", "refusing"], "", Status::Stopped)]
#[case::agent_was_killed(r#"["Broken",0]"#, &["disk"], "", Status::Stopped)]
#[case::image_was_copied(r#"["Stopped",0]"#, &["image"], "", Status::Stopped)]
#[case::download_failed(r#"["Stopped",0]"#, &[], "", Status::Uninitialized)]
#[tokio::test]
async fn a_status_follows_the_agent_and_the_files_lima_keeps(#[case] listed: &str, #[case] files: &[&str], #[case] event: &str, #[case] want: Status) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima_runner(home.path(), &format!("printf '%s\\n' '{listed}'"))?;
    let machine = home.path().join("lima").join(INSTANCE);
    fs_err::write(machine.join("lima.yaml"), "cpus: 3\n")?;
    fs_err::write(machine.join("ha.stdout.log"), format!("{{}}\n{event}\n"))?;
    files.iter().filter(|file| !matches!(**file, "listening" | "refusing")).try_for_each(|file| fs_err::write(machine.join(file), "7\n"))?;
    let listener = files.iter().any(|file| matches!(*file, "listening" | "refusing")).then(|| UnixListener::bind(machine.join("ha.sock"))).transpose()?;
    let _listening = listener.filter(|_| files.contains(&"listening"));
    assert_eq!(lima.instance(INSTANCE).await?.map(|held| held.status), Some(want), "{listed} {files:?}");
    Ok(())
}

#[tokio::test]
async fn a_template_written_after_the_agent_started_restarts_the_machine() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima_runner(home.path(), r#"printf '%s\n' '["Running",7]'"#)?;
    let machine = home.path().join("lima").join(INSTANCE);
    fs_err::write(machine.join("ha.pid"), "7")?;
    fs_err::File::open(machine.join("ha.pid"))?.file().set_modified(SystemTime::UNIX_EPOCH)?;
    fs_err::write(machine.join("ha.stdout.log"), r#"{"status":{"running":true}}"#)?;
    fs_err::write(machine.join("lima.yaml"), serde_json::Value::Object(Configuration::default().template()).to_string())?;
    let held = lima.instance(INSTANCE).await?;
    assert_eq!(held.as_ref().map(|held| held.status), Some(Status::Outdated));
    assert_eq!(Configuration::default().change(INSTANCE, held.as_ref())?, Change::Restart(Map::new()));
    Ok(())
}

#[rstest]
#[case::one_restart(Change::Restart(Map::from_iter([("cpus".to_owned(), json!(3))])), "", &["restart", "--tty=false", "--set", ". += (\"eyJjcHVzIjozfQ==\" | @base64d | from_json)", "zirbana"])]
#[case::create_before_consuming_configuration(Change::Create, "x", &["start", "--name", "zirbana", "--tty=false", "-"])]
#[tokio::test]
async fn lima_step_failure_keeps_its_exit_and_stops_the_sequence(#[case] change: Change, #[case] script: &str, #[case] words: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima_runner(home.path(), "printf '%s\\n' 'guest disk unavailable' >&2\nexit 37")?;
    let configuration = Configuration { provision: vec![Provision::System { script: script.repeat(1 << 20) }], ..Configuration::default() };
    let outcome = time::timeout(Duration::from_secs(3), lima.apply(INSTANCE, &configuration, &change)).await?;
    assert_matches!(outcome, Err(LimaError::Command(CommandError { command, status: ExitStatus::Exited(37), diagnostic }))
        if diagnostic == "guest disk unavailable" && command.contains("bin/limactl "));
    assert_eq!(calls(home.path()).await?, [words.join("\0")], "{change:?}");
    Ok(())
}

#[rstest]
#[case::edited(0)]
#[case::edit_refused(19)]
#[tokio::test]
async fn a_stopped_lima_guest_starts_only_after_its_edit_succeeds(#[case] edit_status: u32) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima_runner(
        home.path(),
        &format!(
            r#"case "$1" in
        edit) printf '%s\n' 'edit outcome' >&2; exit {edit_status} ;;
        start) exit 0 ;;
        *) exit 97 ;;
    esac"#
        ),
    )?;
    let change = Change::Edit(Map::from_iter([("cpus".to_owned(), json!(3)), ("memory".to_owned(), json!("3GiB"))]));
    let outcome = time::timeout(Duration::from_secs(3), lima.apply(INSTANCE, &Configuration::default(), &change)).await?;
    let edit = ["edit", "--tty=false", "--set", r#". += ("eyJjcHVzIjozLCJtZW1vcnkiOiIzR2lCIn0=" | @base64d | from_json)"#, "zirbana"].join("\0");
    let recorded = calls(home.path()).await?;
    match edit_status {
        0 => {
            outcome?;
            assert_eq!(recorded, [edit, "start\0--tty=false\0zirbana".to_owned()]);
        }
        _ => {
            assert_matches!(outcome, Err(LimaError::Command(CommandError { command, status: ExitStatus::Exited(status), diagnostic }))
                if status == edit_status && diagnostic == "edit outcome" && command.contains("bin/limactl "));
            assert_eq!(recorded, [edit]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn creating_the_guest_delivers_the_complete_configuration_on_stdin() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima_runner(home.path(), "cat > \"$LIMA_HOME/received.json\"")?;
    let script = " keep".repeat(1 << 17);
    let configuration = Configuration { provision: vec![Provision::System { script: script.clone() }], ..Configuration::default() };
    time::timeout(Duration::from_secs(3), lima.apply(INSTANCE, &configuration, &Change::Create)).await??;
    assert_eq!(calls(home.path()).await?, ["start\0--name\0zirbana\0--tty=false\0-"]);
    let received = fs_err::tokio::read_to_string(home.path().join("lima/received.json")).await?.parse::<serde_json::Value>()?;
    assert_eq!(received.get("provision"), Some(&json!([{ "mode": "system", "script": script }])));
    Ok(())
}
