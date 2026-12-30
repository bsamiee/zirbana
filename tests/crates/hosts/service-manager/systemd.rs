use core::assert_matches;
use core::error::Error;
use std::path::{Path, PathBuf};

use rstest::rstest;
use tempfile::TempDir;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Field, InstalledService, Manager, Observation, Service, ServiceError};

use super::fixtures::{PREFIX, first, home, service, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

fn running(program: &str) -> Service { Service { program: program.to_owned(), ..sync() } }

fn within(folder: &str) -> Service { Service { working_directory: Some(PathBuf::from(folder)), ..sync() } }

fn with_variable(name: &str, value: &str) -> Service { Service { environment: [(name.to_owned(), value.to_owned())].into(), ..sync() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::program_with_a_nul(Manager::Launchd, running("/opt/sync\0/sync"), Field::Text, "/opt/sync\0/sync")]
#[case::argument_with_a_nul(Manager::Systemd, service("sync", Scope::User, &["/opt/sync/sync", "a\0b"]), Field::Text, "a\0b")]
#[case::value_with_a_nul(Manager::Launchd, with_variable("LOG", "a\0b"), Field::Environment, "LOG")]
#[case::variable_systemd_ignores(Manager::Systemd, with_variable("app.port", "80"), Field::Environment, "app.port")]
#[case::folder_of_two_lines(Manager::Systemd, within("/srv/a\nExecStartPre=/bin/false"), Field::Text, "/srv/a\nExecStartPre=/bin/false")]
#[case::folder_that_ends_in_a_blank(Manager::Systemd, within("/srv/my folder "), Field::Text, "/srv/my folder ")]
#[case::program_below_no_root(Manager::Systemd, running("bin/sync"), Field::Text, "bin/sync")]
#[case::program_of_a_quoted_name(Manager::Systemd, running("/opt/o'brien/sync"), Field::Text, "/opt/o'brien/sync")]
fn what_a_process_would_not_receive_as_declared_is_refused(#[case] manager: Manager, #[case] declared: Service, #[case] want: Field, #[case] text: &str) {
    let refused = Plan::new(&services(manager, Path::new(home(manager))), PREFIX, &[declared], &Observation::default()).map_err(first);
    assert_matches!(refused, Err(ServiceError::Unsupported { field, value, .. }) if field == want && value.starts_with(text));
}

#[rstest]
#[case::words_of_every_kind(&["/opt/my $dir/sync", "say \"hi\"", "a\\", "50%", "", "two\nlines"])]
#[case::word_that_ends_in_a_quote_and_a_blank(&["/opt/sync/sync", "say \"hi\" "])]
#[tokio::test]
async fn the_words_of_an_installed_service_are_read_back(#[case] command: &[&str]) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let (services, declared) = (services(Manager::Systemd, folder.path()), service("sync", Scope::User, command));
    let path = services.unit_path(&declared.id, declared.start);
    fs_err::create_dir_all(path.parent().ok_or("a unit has a folder")?)?;
    fs_err::write(&path, unit(&services.files(&declared)?, &path)?)?;
    let words = command.iter().map(|word| (*word).to_owned()).collect();
    assert_eq!(services.installed(PREFIX, Scope::User).await.map_err(first)?, [InstalledService { service: declared.id, path, command: Some(words) }]);
    Ok(())
}
