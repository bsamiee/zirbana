use std::{collections::BTreeSet, io, os::unix::net::UnixListener, path::PathBuf};

use rstest::rstest;
use sysexits::ExitCode;
use zirbana::literal;
use zirbana_deployment::development::cleanup::Removed;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::checkout;

use super::{CommandOutput, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const UNUSED: &str = "1.4.2";

fn unused_engine(project: &Project) -> io::Result<PathBuf> {
    let folder = EngineHome::User(project.home.path()).path(Location::Directory(Directory::Engine)).join(UNUSED);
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

#[rstest]
#[case::unreachable(|socket| fs_err::os::unix::fs::symlink(&socket, &socket).map(|()| None), ExitCode::Unavailable)]
#[case::deadline(|socket| UnixListener::bind(socket).map(Some), ExitCode::TempFail)]
fn prune_reports_completed_removals_when_docker_fails(#[case] docker: fn(PathBuf) -> io::Result<Option<UnixListener>>, #[case] status: ExitCode) -> io::Result<()> {
    let project = Project::new(&[])?;
    let unused = unused_engine(&project)?;
    let _stalled = docker(project.docker())?;
    let answer = CommandOutput::capture(&mut project.engine(&["--timeout", "3s", "prune", "--json"]))?;
    let removed = answer.report::<Removed>(status)?;
    assert_eq!((removed.engines, fs_err::exists(unused)?), (BTreeSet::from([UNUSED.to_owned()]), false));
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
