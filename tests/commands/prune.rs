use core::time::Duration;
use std::{collections::BTreeSet, io, os::unix::net::UnixListener, path::PathBuf};

use sysexits::ExitCode;
use zirbana::literal;
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};

use super::{CommandOutput, Project, given_time};

// --- [FIXTURES] ------------------------------------------------------------------------

const UNUSED: &str = "1.4.2";

fn unused_engine(project: &Project) -> io::Result<PathBuf> {
    let folder = EngineHome::User(project.home.path()).path(Location::Engines).join(UNUSED);
    fs_err::create_dir_all(&folder)?;
    Ok(folder)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn prune_forgets_a_checkout_once_its_folder_is_gone() -> io::Result<()> {
    let project =
        Project::new(&[("backend.ts", r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:web", source: { python: { path: "./web" } } }] };"#), ("web/main.py", "")])?;
    let root = fs_err::canonicalize(&project.folder)?;
    let records = EngineHome::User(project.home.path()).path(Location::Checkout { project: &checkout(&literal!(Name, "tools"), &root).name });
    let generated = project.engine(&["generate"]).output()?;
    assert_eq!(ExitCode::try_from(generated.status), Ok(ExitCode::Ok), "{generated:?}");
    let prune = || CommandOutput::capture(project.engine(&["prune", "--json"]).current_dir(project.home.path()))?.report::<Removed>(ExitCode::Ok);
    assert_eq!((prune()?.checkouts, fs_err::exists(&records)?), (Vec::new(), true));
    fs_err::remove_dir_all(&project.folder)?;
    assert_eq!((prune()?.checkouts, fs_err::exists(records)?), (vec![root], false));
    Ok(())
}

#[test]
fn prune_reports_what_it_removed_beside_a_docker_it_cannot_reach() -> io::Result<()> {
    let project = Project::new(&[])?;
    let unused = unused_engine(&project)?;
    fs_err::os::unix::fs::symlink(project.docker(), project.docker())?;
    let removed = CommandOutput::capture(&mut project.engine(&["prune", "--json"]))?.report::<Removed>(ExitCode::Unavailable)?;
    assert_eq!((removed.engines, fs_err::exists(unused)?), (BTreeSet::from([UNUSED.to_owned()]), false));
    Ok(())
}

#[tokio::test]
async fn prune_reports_what_it_removed_before_its_time_ran_out_on_docker() -> io::Result<()> {
    let project = Project::new(&[])?;
    let _stalled = UnixListener::bind(project.docker())?;
    let pruning = async |limit: Duration| {
        let unused = unused_engine(&project)?;
        let removed = CommandOutput::capture(&mut project.engine_within(limit, &["prune", "--json"]))?.report::<Removed>(ExitCode::TempFail)?;
        Ok((removed.engines == BTreeSet::from([UNUSED.to_owned()])).then_some(unused))
    };
    assert!(!fs_err::exists(given_time(pruning).await?)?);
    Ok(())
}

#[test]
fn a_second_prune_leaves_the_work_to_the_one_that_runs() -> io::Result<()> {
    let project = Project::new(&[])?;
    let unused = unused_engine(&project)?;
    let running = fs_err::File::create(EngineHome::User(project.home.path()).path(Location::MaintenanceLock))?;
    let prune = || CommandOutput::capture(&mut project.engine(&["prune", "--json"]))?.report::<Removed>(ExitCode::Ok);
    running.lock()?;
    assert_eq!((prune()?.engines, fs_err::exists(&unused)?), (BTreeSet::new(), true));
    running.unlock()?;
    assert_eq!((prune()?.engines, fs_err::exists(unused)?), (BTreeSet::from([UNUSED.to_owned()]), false));
    Ok(())
}
