use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::path::{Path, PathBuf};

use rstest::rstest;
use tempfile::TempDir;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{EnvironmentUpdate, Field, FileKind, InstalledService, Manager, Observation, Schedule, Service, ServiceError, Timing};

use super::fixtures::{HOURLY, PREFIX, first, home, service, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

fn running(program: &str) -> Service { Service { program: program.to_owned(), ..sync() } }

fn within(folder: &str) -> Service { Service { working_directory: Some(PathBuf::from(folder)), ..sync() } }

fn with_variable(name: &str, value: &str) -> Service { Service { environment: [(name.to_owned(), value.to_owned())].into(), ..sync() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_retried_environment_update_distinguishes_missing_and_unrelated_entries_from_an_already_updated_one() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let manager = services(Manager::Systemd, folder.path());
    let stated = with_variable("REGION", "west");
    let path = manager.owned_paths(&stated.id).into_iter().find(|(_, kind)| *kind == FileKind::Env).ok_or("no environment file")?.0;
    let refresh = async |key: &str| manager.update_systemd_environment::<ServiceError>(&stated.id, None, key, |current| Ok(Some(current.to_owned()))).await;
    let absent = refresh("REGION").await?;
    fs_err::create_dir_all(&manager.user.state)?;
    fs_err::write(&path, unit(&manager.files(&stated)?, &path)?)?;
    let missing = refresh("ZONE").await?;
    let unrelated = manager.update_systemd_environment::<ServiceError>(&stated.id, None, "REGION", |_| Ok(None)).await?;
    let retried = refresh("REGION").await?;
    assert_eq!([absent, missing, unrelated, retried], [EnvironmentUpdate::Missing, EnvironmentUpdate::Missing, EnvironmentUpdate::Unrelated, EnvironmentUpdate::Updated]);
    Ok(())
}

#[rstest]
#[case::as_stated(Duration::from_hours(2), "TimeoutStartSec=2h\n")]
#[case::finer_than_systemd_counts(Duration::from_secs(100) / 3, "TimeoutStartSec=33s 333ms 333µs\n")]
#[case::zero_which_systemd_reads_as_no_limit(Duration::ZERO, "TimeoutStartSec=1µs\n")]
fn a_run_on_a_schedule_ends_after_its_time(#[case] within: Duration, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let stated = Service { schedule: Some(Schedule { timing: Timing::Interval(HOURLY), within }), ..sync() };
    let run = unit(&services(Manager::Systemd, Path::new("/home/dev")).files(&stated)?, Path::new("/home/dev/.config/systemd/user/example.sync.service"))?;
    assert!(run.contains(want), "{run}");
    Ok(())
}

#[rstest]
#[case::program_with_a_nul(Manager::Launchd, running("/opt/sync\0/sync"), Field::Text, "/opt/sync\0/sync")]
#[case::argument_with_a_nul(Manager::Launchd, service("sync", Scope::User, &["/opt/sync/sync", "a\0b"]), Field::Text, "a\0b")]
#[case::argument_with_a_nul(Manager::Systemd, service("sync", Scope::User, &["/opt/sync/sync", "a\0b"]), Field::Text, "a\0b")]
#[case::value_with_a_nul(Manager::Launchd, with_variable("LOG", "a\0b"), Field::Environment, "LOG")]
#[case::variable_systemd_ignores(Manager::Systemd, with_variable("app.port", "80"), Field::Environment, "app.port")]
#[case::folder_of_two_lines(Manager::Systemd, within("/srv/a\nExecStartPre=/bin/false"), Field::Text, "/srv/a\nExecStartPre=/bin/false")]
#[case::folder_that_ends_in_a_blank(Manager::Systemd, within("/srv/my folder "), Field::Text, "/srv/my folder ")]
#[case::program_below_no_root(Manager::Systemd, running("bin/sync"), Field::Text, "bin/sync")]
#[case::program_of_a_quoted_name(Manager::Systemd, running("/opt/o'brien/sync"), Field::Text, "/opt/o'brien/sync")]
fn what_a_process_would_not_receive_as_stated_is_refused(#[case] manager: Manager, #[case] stated: Service, #[case] want: Field, #[case] text: &str) {
    let refused = services(manager, Path::new(home(manager))).plan(PREFIX, &[stated], &Observation::default()).map_err(first);
    assert_matches!(refused, Err(ServiceError::Unsupported { field, found, .. }) if field == want && found.starts_with(text));
}

#[rstest]
#[case::words_of_every_kind(&["/opt/my $dir/sync", "say \"hi\"", "a\\", "50%", "", "two\nlines"])]
#[case::word_that_ends_in_a_quote_and_a_blank(&["/opt/sync/sync", "say \"hi\" "])]
#[tokio::test]
async fn the_words_of_an_installed_service_are_read_back(#[case] command: &[&str]) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (services, stated) = (services(Manager::Systemd, folder.path()), service("sync", Scope::User, command));
    let path = services.unit_path(&stated.id, stated.start);
    fs_err::create_dir_all(path.parent().ok_or("a unit has a folder")?)?;
    fs_err::write(&path, unit(&services.files(&stated)?, &path)?)?;
    let words = command.iter().map(|word| (*word).to_owned()).collect();
    assert_eq!(services.installed(PREFIX, Scope::User).await.map_err(first)?, [InstalledService { service: stated.id, path, command: Some(words) }]);
    Ok(())
}
