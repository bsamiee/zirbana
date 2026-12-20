use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::time;
use zirbana_docker::error::{At, DockerError};
use zirbana_docker::guest::{Guest, carried, observe_guest};

const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

fn lima_runner(home: &Path, script: &str) -> io::Result<PathBuf> {
    let root = home.join(".zirbana");
    let runner = root.join("bin/limactl");
    fs_err::create_dir_all(root.join("lima/zirbana"))?;
    fs_err::create_dir_all(root.join("bin"))?;
    fs_err::write(&runner, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$LIMA_HOME/calls\"\n{script}\n"))?;
    fs_err::set_permissions(&runner, Permissions::from_mode(0o755))?;
    Ok(runner)
}

#[rstest]
#[case::no_lima_home(false)]
#[case::empty_lima_home(true)]
#[tokio::test]
async fn observing_a_home_without_an_instance_leaves_it_untouched(#[case] lima_home: bool) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let root = home.path().join(".zirbana");
    let parent = match lima_home {
        true => root.join("lima"),
        false => root.clone(),
    };
    fs_err::tokio::create_dir_all(&parent).await?;
    assert_eq!(observe_guest(home.path(), OsStr::new(PATH)).await?, None);
    let entries = fs_err::read_dir(&root)?.map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<BTreeSet<_>>>()?;
    assert_eq!(entries, lima_home.then_some(parent.clone()).into_iter().collect());
    assert_eq!(fs_err::read_dir(&parent)?.next().transpose()?.map(|entry| entry.path()), None);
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
    let observation = observe_guest(home.path(), OsStr::new(PATH)).await;
    assert_matches!(observation, Err(DockerError::GuestRunner { instance: observed, runner: needed }) if observed == instance && needed == runner);
    assert_eq!(fs_err::tokio::read_to_string(&evidence).await?, "cpus: 3\n");
    assert!(!fs_err::tokio::try_exists(root.join("bin")).await?);
    Ok(())
}

#[rstest]
#[case::running(0)]
#[case::listing_cannot_complete(23)]
#[tokio::test]
async fn guest_observation_reads_the_named_lima_listing_or_its_exit(#[case] status: i64) -> Result<(), Box<dyn core::error::Error>> {
    const LISTING: &str = r#"{"name":"zirbana","status":"Running","arch":"aarch64"}"#;
    let home = TempDir::new_in("/tmp")?;
    let runner = lima_runner(home.path(), &format!("printf '%s\\n' '{LISTING}'\nexit {status}"))?;
    let observation = time::timeout(Duration::from_secs(3), observe_guest(home.path(), OsStr::new(PATH))).await?;
    let words = ["list", "--json", "zirbana"];
    let recorded = fs_err::tokio::read_to_string(home.path().join(".zirbana/lima/calls")).await?;
    assert_eq!(recorded.lines().collect::<Vec<_>>(), words);
    match status {
        0 => assert_eq!(observation?, Some(format!("{LISTING}\n").into_bytes())),
        _ => {
            let expected = format!("{:?}", Command::new(runner).args(words));
            assert_matches!(observation, Err(DockerError::Exited { at: At::Here, command, status: received, .. }) if received == status && command.ends_with(&expected));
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
    let runner = lima_runner(home.path(), "exit 37")?;
    let configuration = body.repeat(1 << 20);
    let outcome = time::timeout(Duration::from_secs(3), carried(&guest, &configuration, home.path(), OsStr::new(PATH))).await?;
    let expected = format!("{:?}", Command::new(runner).args(words));
    assert_matches!(outcome, Err(DockerError::Exited { at: At::Here, command, status: 37, .. }) if command.ends_with(&expected));
    let recorded = fs_err::tokio::read_to_string(home.path().join(".zirbana/lima/calls")).await?;
    assert_eq!(recorded.lines().collect::<Vec<_>>(), words, "{guest:?}");
    Ok(())
}

#[rstest]
#[case::restarted(0)]
#[case::restart_failed(41)]
#[tokio::test]
async fn failed_lima_edit_restarts_a_previously_running_guest_and_keeps_both_failures(#[case] restart_status: i64) -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    let runner = lima_runner(home.path(), &format!("case \"$1\" in\nstop) exit 0;;\nedit) exit 19;;\nstart) exit {restart_status};;\n*) exit 97;;\nesac"))?;
    let guest = Guest::Made { running: true, edits: Some(nev![".cpus = 3".to_owned()]) };
    let outcome = time::timeout(Duration::from_secs(3), carried(&guest, "", home.path(), OsStr::new(PATH))).await?;
    let (stop, edit, start) = (["stop", "zirbana"], ["edit", "--tty=false", "--set", ".cpus = 3", "zirbana"], ["start", "--tty=false", "zirbana"]);
    let expected_edit = format!("{:?}", Command::new(&runner).args(edit));
    let expected_start = format!("{:?}", Command::new(&runner).args(start));
    let failure = outcome.err().ok_or_else(|| io::Error::other("Lima accepted the rejected edit"))?;
    let (edit_failure, restart_failure) = match failure {
        DockerError::GuestRecovery { failure, restore } => (*failure, Some(*restore)),
        failure => (failure, None),
    };
    assert_matches!(edit_failure, DockerError::Exited { at: At::Here, command, status: 19, .. } if command.ends_with(&expected_edit));
    match restart_status {
        0 => assert!(restart_failure.is_none(), "{restart_failure:?}"),
        _ => assert_matches!(restart_failure, Some(DockerError::Exited { at: At::Here, command, status, .. }) if status == restart_status && command.ends_with(&expected_start)),
    }
    let recorded = fs_err::tokio::read_to_string(home.path().join(".zirbana/lima/calls")).await?;
    assert_eq!(recorded.lines().collect::<Vec<_>>(), stop.into_iter().chain(edit).chain(start).collect::<Vec<_>>());
    Ok(())
}

#[tokio::test]
async fn creating_the_guest_delivers_the_complete_configuration_on_stdin() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new_in("/tmp")?;
    lima_runner(home.path(), "cat > \"$LIMA_HOME/received.yaml\"")?;
    let configuration = "arch: aarch64\ncpus: 3\nmounts: []\n";
    time::timeout(Duration::from_secs(3), carried(&Guest::Make, configuration, home.path(), OsStr::new(PATH))).await??;
    let folder = home.path().join(".zirbana/lima");
    let recorded = fs_err::tokio::read_to_string(folder.join("calls")).await?;
    assert_eq!(recorded.lines().collect::<Vec<_>>(), ["start", "--name", "zirbana", "--tty=false", "-"]);
    assert_eq!(fs_err::tokio::read_to_string(folder.join("received.yaml")).await?, configuration);
    Ok(())
}
