use std::{io, os::unix::net::UnixListener};

use zirbana_deployment::host::paths::{Directory, EngineHome, Location};

use super::{CommandOutput, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

fn listed(project: &Project, directory: Directory) -> io::Result<usize> {
    let folder = EngineHome::User(project.home.path()).path(Location::Directory(directory));
    Ok(fs_err::read_dir(folder)?.count())
}

fn generated() -> io::Result<Project> {
    let project =
        Project::new(&[("backend.ts", r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:web", source: { node: { path: "./web" } } }] };"#), ("web/package.json", "{}")])?;
    let answer = CommandOutput::capture(&mut project.engine(&["generate"]))?;
    let unused = EngineHome::User(project.home.path()).path(Location::Engine { version: "1.4.2" });
    fs_err::create_dir_all(unused.with_file_name(""))?;
    (answer.status == Some(0)).then_some(project).ok_or_else(|| io::Error::other(answer.stderr))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn prune_forgets_a_checkout_once_its_folder_is_gone() -> io::Result<()> {
    let project = generated()?;
    let kept = CommandOutput::capture(&mut project.engine(&["prune"]))?;
    assert_eq!((kept.status, listed(&project, Directory::Checkouts)?, listed(&project, Directory::Engine)?), (Some(0), 1, 0), "{}", kept.stderr);
    fs_err::remove_dir_all(project.folder.path())?;
    let gone = CommandOutput::capture(project.engine(&["prune"]).current_dir(project.home.path()))?;
    assert_eq!((gone.status, listed(&project, Directory::Checkouts)?), (Some(0), 0), "{}", gone.stderr);
    Ok(())
}

#[test]
fn one_part_that_fails_holds_back_no_other_part_of_a_prune() -> io::Result<()> {
    let project = generated()?;
    fs_err::os::unix::fs::symlink(project.docker(), project.docker())?;
    let answer = CommandOutput::capture(&mut project.engine(&["prune"]))?;
    let named = answer.stderr.contains(&project.docker().display().to_string());
    assert_eq!((answer.status, answer.stdout.as_str(), named, listed(&project, Directory::Engine)?), (Some(69), "engine 1.4.2\n", true, 0), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_prune_out_of_time_lists_what_it_removed_until_then() -> io::Result<()> {
    let project = generated()?;
    let _docker = UnixListener::bind(project.docker())?;
    let answer = CommandOutput::capture(&mut project.engine(&["--timeout", "3s", "prune"]))?;
    assert_eq!((answer.status, answer.stdout.as_str(), listed(&project, Directory::Engine)?), (Some(75), "engine 1.4.2\n", 0), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_second_prune_leaves_the_work_to_the_one_that_runs() -> io::Result<()> {
    let project = generated()?;
    let running = fs_err::File::create(EngineHome::User(project.home.path()).path(Location::MaintenanceLock))?;
    running.lock()?;
    let beside = CommandOutput::capture(&mut project.engine(&["prune"]))?;
    assert_eq!((beside.status, listed(&project, Directory::Engine)?), (Some(0), 1), "{}", beside.stderr);
    running.unlock()?;
    let after = CommandOutput::capture(&mut project.engine(&["prune"]))?;
    assert_eq!((after.status, listed(&project, Directory::Engine)?), (Some(0), 0), "{}", after.stderr);
    Ok(())
}
