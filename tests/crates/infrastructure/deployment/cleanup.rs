use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rstest::rstest;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Daemon, Lifecycle, Ready, backend, daemon, local};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use zirbana_deployment::machines::bootstrap::{EngineFiles, timer};
use zirbana_deployment::machines::daemons::{manager, service};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::document;
use zirbana_service_manager::supervision::{Manager, Scope};
use zirbana_service_manager::{Service, ServiceId, ServiceManager};

// --- [VALUES] --------------------------------------------------------------------------

const ENGINES: [&str; 3] = ["1.4.2", "1.5.0", env!("CARGO_PKG_VERSION")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Unit {
    Timer,
    ProbedDaemon,
    Running(&'static str),
    Unreadable,
}

impl Unit {
    fn files(self, services: &ServiceManager, home: EngineHome<'_>) -> Outcome<BTreeMap<PathBuf, Content>> {
        let running = |program: &Path| Service { id: ServiceId::new(format!("{RESOURCE_PREFIX}sync"), Scope::User), program: program.display().to_string(), .. };
        Ok(match self {
            Self::Timer => services.files(&timer(home, services.manager)?)?,
            Self::ProbedDaemon => {
                let probe = Ready::exec(["test", "-e", "/run/relay"]);
                let declared = supervised(daemon("relay", ["/opt/relay"]).keep(Lifecycle::new().ready(probe).start_timeout("30s")))?;
                let daemon = declared.daemons.first().ok_or("relay daemon")?;
                services.files(&service(RESOURCE_PREFIX, daemon, &services.home, &services.home))?
            }
            Self::Running(version) => services.files(&running(&home.path(Location::Engine { version })))?,
            Self::Unreadable => services.files(&running(Path::new("/opt/sync")))?.into_keys().map(|path| (path, Content::file(b"[Service]\nExecStart=/opt/a \\\n", 0o644))).collect(),
        })
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn supervised(daemon: Daemon) -> Outcome<Resources> {
    let document = document(&backend("tools").local(local().daemons(daemon)))?;
    Ok(Intent::local(&document, Manager::Systemd, &NativeNames::default()).map_err(DeploymentError::from)?.resources)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_unit_runs_an_older_one(Manager::Launchd, &[Unit::Running("1.4.2")], Some("1.5.0"), &["1.5.0", ENGINES[2]])]
#[case::a_timer_runs_the_current_one(Manager::Systemd, &[Unit::Timer], Some("1.5.0"), &["1.4.2", ENGINES[2]])]
#[case::a_probe_runs_the_current_one(Manager::Systemd, &[Unit::ProbedDaemon], Some("1.5.0"), &["1.4.2", ENGINES[2]])]
#[case::the_current_one_is_unknown(Manager::Systemd, &[Unit::Timer], None, &[])]
#[case::a_unit_cannot_be_read(Manager::Systemd, &[Unit::Timer, Unit::Unreadable], Some("1.5.0"), &[])]
#[tokio::test]
async fn only_engines_unreferenced_by_installed_units_can_be_removed(#[case] native: Manager, #[case] units: &[Unit], #[case] current: Option<&str>, #[case] unused: &[&str]) -> Outcome {
    let folder = tempfile::TempDir::new()?;
    let home = folder.path().join("a&b<c> d $v%1");
    let (services, engine_home) = (ServiceManager { manager: native, ..manager(Machine::LOCAL, &home) }, EngineHome::User(&home));
    for unit in units {
        Machine::LOCAL.place(unit.files(&services, engine_home)?).await?;
    }
    let installed = services.installed(RESOURCE_PREFIX, Scope::User).await.map_err(DeploymentError::from)?;
    let held = EngineFiles { versions: ENGINES.map(str::to_owned).into(), current: current.map(str::to_owned), services: installed };
    assert_eq!(held.unused(engine_home), unused.iter().copied().map(str::to_owned).collect::<BTreeSet<_>>(), "{held:?}");
    Ok(())
}

#[rstest]
#[case::of_a_user(EngineHome::User(Path::new("/home/ops")))]
#[case::of_the_system(EngineHome::System)]
fn no_lock_leaves_with_the_folder_that_an_uninstall_removes(#[case] home: EngineHome<'_>) {
    let folder = home.path(Location::Data);
    let inside = [Location::InstallLock, Location::MaintenanceLock].map(|lock| home.path(lock)).into_iter().filter(|lock| lock.starts_with(&folder)).collect::<Vec<_>>();
    assert_eq!(inside, Vec::<PathBuf>::new(), "whoever holds a deleted lock keeps nobody out");
}
