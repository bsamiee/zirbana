use core::assert_matches;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rstest::rstest;
use serde_json::{Map, json};
use tempfile::TempDir;
use tokio::time;
use zirbana_lima::configuration::Provision;
use zirbana_lima::{Change, Configuration, Lima, LimaError};
use zirbana_machine::MachineError;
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
    assert_matches!(observation, Err(LimaError::NotInstalled { instance, program }) if instance == INSTANCE && program == home.path().join("bin/limactl"));
    assert_eq!(fs_err::tokio::read_to_string(&evidence).await?, "cpus: 3\n");
    assert!(!fs_err::tokio::try_exists(home.path().join("bin")).await?);
    Ok(())
}

#[rstest]
#[case::stop_before_edit(Change::Edit { running: true, settings: Map::from_iter([("cpus".to_owned(), json!(3))]) }, "", &["stop", "zirbana"])]
#[case::create_before_consuming_configuration(Change::Create, "x", &["start", "--name", "zirbana", "--tty=false", "-"])]
#[tokio::test]
async fn lima_step_failure_keeps_its_exit_and_stops_the_sequence(#[case] change: Change, #[case] script: &str, #[case] words: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = lima_runner(home.path(), "printf '%s\\n' 'guest disk unavailable' >&2\nexit 37")?;
    let configuration = Configuration { provision: vec![Provision::System { script: script.repeat(1 << 20) }], ..Configuration::default() };
    let outcome = time::timeout(Duration::from_secs(3), lima.apply(INSTANCE, &configuration, &change)).await?;
    assert_matches!(outcome, Err(LimaError::Machine(MachineError::Command { source: CommandError { command, status: ExitStatus::Exited(37), diagnostic }, .. }))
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
    let change = Change::Edit { running: false, settings: Map::from_iter([("cpus".to_owned(), json!(3)), ("memory".to_owned(), json!("3GiB"))]) };
    let outcome = time::timeout(Duration::from_secs(3), lima.apply(INSTANCE, &Configuration::default(), &change)).await?;
    let edit = ["edit", "--tty=false", "--set", r#". += ("eyJjcHVzIjozLCJtZW1vcnkiOiIzR2lCIn0=" | @base64d | from_json)"#, "zirbana"].join("\0");
    let recorded = calls(home.path()).await?;
    match edit_status {
        0 => {
            outcome?;
            assert_eq!(recorded, [edit, "start\0--tty=false\0zirbana".to_owned()]);
        }
        _ => {
            assert_matches!(outcome, Err(LimaError::Machine(MachineError::Command { source: CommandError { command, status: ExitStatus::Exited(status), diagnostic }, .. }))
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
