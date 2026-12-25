use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use proptest::property_test;
use rstest::rstest;
use zirbana::names::Name;
use zirbana_deployment::development::cleanup::{EngineFiles, plan};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::bootstrap::timer;
use zirbana_deployment::machines::daemons::{manager, service};
use zirbana_deployment::ownership::checkout;
use zirbana_machine::Machine;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Manager, Service, ServiceId, ServiceManager};

use crate::daemons::daemons;

// --- [FIXTURES] ------------------------------------------------------------------------

const ENGINES: [&str; 3] = ["1.4.2", "1.5.0", env!("CARGO_PKG_VERSION")];

fn set(items: &[&str]) -> BTreeSet<String> { items.iter().map(|&item| item.to_owned()).collect() }

#[derive(Debug, Clone, Copy)]
enum Unit {
    Timer,
    ProbedDaemon,
    Running(&'static str),
    Unreadable,
}

impl Unit {
    fn files(self, services: &ServiceManager, home: EngineHome<'_>) -> Result<BTreeMap<PathBuf, Entry>, Box<dyn Error>> {
        let running = |program: &Path| Service { id: ServiceId::new("zirbana.tools.local.sync".to_owned(), Scope::User), program: program.display().to_string(), .. };
        Ok(match self {
            Self::Timer => services.files(&timer(services, home)?)?,
            Self::ProbedDaemon => {
                let daemon = daemons(r#"{"id":"daemon:relay","command":["/opt/relay"],"keep":{"ready":{"exec":["test","-e","/run/relay"],"within":"30s"}}}"#)?.pop().ok_or("one daemon is stated")?;
                services.files(&service("zirbana.tools.local.", &daemon, &services.home, &services.home))?
            }
            Self::Running(version) => services.files(&running(&home.path(Location::Engine { version })))?,
            Self::Unreadable => services.files(&running(Path::new("/opt/sync")))?.into_keys().map(|path| (path, Entry::File(b"[Service]\nExecStart=/opt/a \\\n".to_vec()))).collect(),
        })
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing_runs_one(Manager::Systemd, &[], Some("1.5.0"), &ENGINES)]
#[case::a_unit_runs_an_older_one(Manager::Launchd, &[Unit::Running("1.4.2")], Some("1.5.0"), &["1.5.0", ENGINES[2]])]
#[case::a_timer_runs_the_current_one(Manager::Launchd, &[Unit::Timer], Some("1.5.0"), &["1.4.2", ENGINES[2]])]
#[case::a_timer_runs_the_current_one(Manager::Systemd, &[Unit::Timer], Some("1.5.0"), &["1.4.2", ENGINES[2]])]
#[case::a_probe_runs_the_current_one(Manager::Systemd, &[Unit::ProbedDaemon], Some("1.5.0"), &["1.4.2", ENGINES[2]])]
#[case::the_current_one_is_unknown(Manager::Launchd, &[Unit::Timer], None, &[])]
#[case::a_unit_cannot_be_read(Manager::Systemd, &[Unit::Running("1.4.2"), Unit::Unreadable], Some("1.5.0"), &[])]
#[tokio::test]
async fn an_engine_goes_once_no_unit_can_run_it(
    #[case] native: Manager,
    #[case] units: &[Unit],
    #[case] current: Option<&str>,
    #[case] unused: &[&str],
    #[values("a&b<c>", "d $v%1")] home: &str,
) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::TempDir::new()?;
    let home = folder.path().join(home);
    let (services, engine_home) = (ServiceManager { manager: native, ..manager(Machine::Local, &home) }, EngineHome::User(&home));
    let files = units.iter().map(|unit| unit.files(&services, engine_home)).collect::<Result<Vec<_>, _>>()?;
    files.into_iter().flatten().try_for_each(|(path, entry)| {
        fs_err::create_dir_all(path.with_file_name(""))?;
        match entry {
            Entry::File(bytes) => fs_err::write(path, bytes),
            Entry::Link(target) => fs_err::os::unix::fs::symlink(target, path),
        }
    })?;
    let engines = ENGINES.map(|version| (version.to_owned(), engine_home.path(Location::Engine { version })));
    let current = current.map(|version| engine_home.path(Location::Engine { version }));
    let installed = services.installed("zirbana.", Scope::User).await.map_err(|failures| failures.first().to_string())?;
    let held = EngineFiles { current, engines: engines.into(), services: installed };
    assert_eq!(plan(engine_home, &held), set(unused), "{held:?}");
    Ok(())
}

#[property_test]
fn each_folder_has_a_project_of_its_own_whose_name_a_container_can_take(#[strategy = "[a-zA-Z0-9_. \u{645}-]{1,80}"] folder: String) {
    let backend = Name::try_new("tools")?;
    let [first, second] = ["/work/one", "/work/two"].map(|parent| checkout(&backend, &Path::new(parent).join(&folder)).container_name("web"));
    prop_assert_eq!(&first, &checkout(&backend, &Path::new("/work/one").join(&folder)).container_name("web"));
    prop_assert_ne!(&first, &second);
    prop_assert!(
        first.split('.').all(|label| (1..=63).contains(&label.len()) && label.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) && !label.starts_with('-') && !label.ends_with('-')),
        "{}",
        first
    );
}
