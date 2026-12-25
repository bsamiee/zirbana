use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::property_test;
use rstest::rstest;
use zirbana::names::Name;
use zirbana_build::WorkingTree;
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
                let daemon = daemons(r#"{"id":"daemon:relay","command":["/opt/relay"],"keep":{"ready":{"exec":["test","-e","/run/relay"],"within":"30s"}}}"#)?.remove(0);
                services.files(&service("zirbana.tools.local.", &daemon, &services.home, &services.home))?
            }
            Self::Running(version) => services.files(&running(&home.path(Location::Engine { version })))?,
            Self::Unreadable => services.files(&running(Path::new("/opt/sync")))?.into_keys().map(|path| (path, Entry::File(b"[Service]\nExecStart=/opt/a \\\n".to_vec()))).collect(),
        })
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing_runs_one(&[], Some("1.5.0"), &ENGINES)]
#[case::a_unit_runs_an_older_one(&[Unit::Running("1.4.2")], Some("1.5.0"), &["1.5.0", ENGINES[2]])]
#[case::the_timer_runs_the_current_one(&[Unit::Timer], Some("1.5.0"), &["1.4.2", ENGINES[2]])]
#[case::a_probe_runs_the_current_one(&[Unit::ProbedDaemon], Some("1.5.0"), &["1.4.2", ENGINES[2]])]
#[case::the_current_one_is_unknown(&[Unit::Timer], None, &[])]
#[case::a_unit_cannot_be_read(&[Unit::Running("1.4.2"), Unit::Unreadable], Some("1.5.0"), &[])]
#[tokio::test]
async fn an_engine_goes_once_no_unit_can_run_it(
    #[case] units: &[Unit],
    #[case] current: Option<&str>,
    #[case] unused: &[&str],
    #[values(Manager::Launchd, Manager::Systemd)] native: Manager,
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
    prop_assert!(first.split('.').all(|label| (1..=63).contains(&label.len()) && label.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) && !label.starts_with('-') && !label.ends_with('-')), "{}", first);
}

#[tokio::test]
async fn a_snapshot_goes_with_its_worktree_and_an_unfinished_one_after_its_write_window() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::TempDir::new()?;
    let (cache, project) = (folder.path().join("snapshots"), folder.path().join("project"));
    let oldest = Timestamp::constant(1_795_521_600, 0);
    let at = |seconds: i64| SystemTime::UNIX_EPOCH + (oldest + SignedDuration::from_secs(seconds)).as_duration().unsigned_abs();
    fs_err::create_dir_all(&project)?;
    let snapshots = [("active", Some(&project), at(-1)), ("deleted", Some(&folder.path().join("gone")), at(1)), ("expired", None, at(-1)), ("boundary", None, at(0)), ("writing", None, at(1))];
    snapshots.into_iter().try_for_each(|(key, worktree, modified)| {
        let path = cache.join(key);
        fs_err::create_dir_all(&path)?;
        worktree.map(|worktree| fs_err::write(path.join("config"), format!("[core]\nworktree = \"{}\"\n", worktree.display()))).transpose()?;
        fs_err::File::open(path)?.set_modified(modified)
    })?;
    fs_err::write(cache.join(".ordinary-file"), b"unrelated")?;
    let (removed, failures) = WorkingTree::prune(cache.clone(), oldest).await?;
    let left = fs_err::read_dir(&cache)?.map(|entry| Ok(entry?.file_name().display().to_string())).collect::<io::Result<BTreeSet<_>>>()?;
    assert_eq!((removed, failures.len(), left), (2, 0, set(&[".ordinary-file", "active", "boundary", "writing"])));
    Ok(())
}
