use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::time;
use zirbana_docker::guest::{Guest, carried, listing};
use zirbana_docker::{At, DockerError};

const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

fn lima_runner(home: &Path, script: &str) -> io::Result<PathBuf> {
    let root = home.join(".zirbana");
    let runner = root.join("bin/limactl");
    fs_err::create_dir_all(root.join("lima/zirbana"))?;
    fs_err::create_dir_all(root.join("bin"))?;
    fs_err::write(&runner, format!("#!/bin/sh\nprintf '%s\\000' \"$@\" '' >> \"$LIMA_HOME/calls\"\n{script}\n"))?;
    fs_err::set_permissions(&runner, Permissions::from_mode(0o755))?;
    Ok(runner)
}

async fn calls(home: &Path) -> io::Result<Vec<String>> { Ok(fs_err::tokio::read_to_string(home.join(".zirbana/lima/calls")).await?.split_terminator("\0\0").map(str::to_owned).collect()) }

#[rstest]
#[case::no_lima_home(false)]
#[case::only_another_instance(true)]
#[tokio::test]
async fn observing_a_home_without_an_instance_leaves_it_untouched(#[case] lima_home: bool) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let root = home.path().join(".zirbana");
    let other = root.join("lima/other-guest/lima.yaml");
    match lima_home {
        true => {
            fs_err::tokio::create_dir_all(root.join("lima/other-guest")).await?;
            fs_err::tokio::write(&other, "cpus: 7\n").await?;
        }
        false => fs_err::tokio::create_dir(&root).await?,
    }
    assert_eq!(listing(home.path(), OsStr::new(PATH)).await?, None);
    let entries = fs_err::read_dir(&root)?.map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()?;
    assert_eq!(entries, lima_home.then(|| root.join("lima")).into_iter().collect());
    match lima_home {
        true => {
            let guests = fs_err::read_dir(root.join("lima"))?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
            assert_eq!(guests, ["other-guest"]);
            assert_eq!(fs_err::tokio::read_to_string(other).await?, "cpus: 7\n");
        }
        false => (),
    }
    Ok(())
}

#[tokio::test]
async fn observing_an_existing_instance_without_its_runner_reports_both_paths() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let root = home.path().join(".zirbana");
    let instance = root.join("lima/zirbana");
    let runner = root.join("bin/limactl");
    fs_err::tokio::create_dir_all(&instance).await?;
    let evidence = instance.join("lima.yaml");
    fs_err::tokio::write(&evidence, "cpus: 3\n").await?;
    let alternative = home.path().join("elsewhere");
    fs_err::create_dir(&alternative)?;
    let alternative_runner = alternative.join("limactl");
    fs_err::write(&alternative_runner, "#!/bin/sh\nprintf '%s\\n' 'unexpected runner'\n")?;
    fs_err::set_permissions(&alternative_runner, Permissions::from_mode(0o755))?;
    let observation = listing(home.path(), alternative.as_os_str()).await;
    assert_matches!(observation, Err(DockerError::GuestRunner { instance: observed, runner: needed }) if observed == instance && needed == runner);
    assert_eq!(fs_err::tokio::read_to_string(&evidence).await?, "cpus: 3\n");
    assert!(!fs_err::tokio::try_exists(root.join("bin")).await?);
    Ok(())
}

#[rstest]
#[case::running(0, r#"{"name":"zirbana","status":"Running","arch":"aarch64"}"#)]
#[case::whitespace_is_no_listing(0, " \t")]
#[case::listing_cannot_complete(23, r#"{"name":"zirbana","status":"Running","arch":"aarch64"}"#)]
#[tokio::test]
async fn guest_observation_reads_the_named_lima_listing_or_its_exit(#[case] status: i64, #[case] body: &str) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let runner = lima_runner(home.path(), &format!("printf '%s\\n' '{body}'\nprintf '%s\\n' 'guest metadata unreadable' >&2\nexit {status}"))?;
    let observation = time::timeout(Duration::from_secs(3), listing(home.path(), OsStr::new(PATH))).await?;
    assert_eq!(calls(home.path()).await?, ["list\0--format\0json\0zirbana"]);
    match status {
        0 => assert_eq!(observation?, (!body.trim().is_empty()).then(|| format!("{body}\n").into_bytes())),
        _ => {
            assert_matches!(observation, Err(DockerError::Exited { at: At::Here, command, status: received, said })
                if received == status && said == "guest metadata unreadable\n" && command.contains(runner.to_str().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?));
        }
    }
    Ok(())
}

#[rstest]
#[case::stop_before_edit(Guest::Made { running: true, edits: Some(nev![".cpus = 3".to_owned()]) }, "", &["stop", "zirbana"])]
#[case::create_before_consuming_configuration(Guest::Make, "x", &["start", "--name", "zirbana", "--tty=false", "-"])]
#[tokio::test]
async fn lima_step_failure_keeps_its_exit_and_stops_the_sequence(#[case] guest: Guest, #[case] body: &str, #[case] words: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let runner = lima_runner(home.path(), "printf '%s\\n' 'guest disk unavailable' >&2\nexit 37")?;
    let configuration = body.repeat(1 << 20);
    let outcome = time::timeout(Duration::from_secs(3), carried(&guest, &configuration, home.path(), OsStr::new(PATH))).await?;
    assert_matches!(outcome, Err(DockerError::Exited { at: At::Here, command, status: 37, said })
        if said == "guest disk unavailable\n" && command.contains(runner.to_str().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?));
    assert_eq!(calls(home.path()).await?, [words.join("\0")], "{guest:?}");
    Ok(())
}

#[rstest]
#[case::edited(0)]
#[case::edit_refused(19)]
#[tokio::test]
async fn a_stopped_lima_guest_starts_only_after_its_edit_succeeds(#[case] edit_status: i64) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let edits = r#".memory = "3GiB""#.to_owned();
    let runner = lima_runner(
        home.path(),
        &format!(
            r#"case "$1" in
        edit) printf '%s\n' 'edit outcome' >&2; exit {edit_status} ;;
        start) exit 0 ;;
        *) exit 97 ;;
    esac"#
        ),
    )?;
    let guest = Guest::Made { running: false, edits: Some(nev![".cpus = 3".to_owned(), edits]) };
    let outcome = time::timeout(Duration::from_secs(3), carried(&guest, "", home.path(), OsStr::new(PATH))).await?;
    let edit = ["edit", "--tty=false", "--set", ".cpus = 3", "--set", r#".memory = "3GiB""#, "zirbana"].join("\0");
    let recorded = calls(home.path()).await?;
    match edit_status {
        0 => {
            outcome?;
            assert_eq!(recorded, [edit, "start\0--tty=false\0zirbana".to_owned()]);
        }
        _ => {
            assert_matches!(outcome, Err(DockerError::Exited { at: At::Here, command, status, said })
                if status == edit_status && said == "edit outcome\n" && command.contains(runner.to_str().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?));
            assert_eq!(recorded, [edit]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn creating_the_guest_delivers_the_complete_configuration_on_stdin() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    lima_runner(home.path(), "cat > \"$LIMA_HOME/received.yaml\"")?;
    let configuration = format!("arch: aarch64\ncpus: 3\n#{}\nmounts: []\n", " keep".repeat(1 << 17));
    time::timeout(Duration::from_secs(3), carried(&Guest::Make, &configuration, home.path(), OsStr::new(PATH))).await??;
    let folder = home.path().join(".zirbana/lima");
    assert_eq!(calls(home.path()).await?, ["start\0--name\0zirbana\0--tty=false\0-"]);
    assert_eq!(fs_err::tokio::read_to_string(folder.join("received.yaml")).await?, configuration);
    Ok(())
}
