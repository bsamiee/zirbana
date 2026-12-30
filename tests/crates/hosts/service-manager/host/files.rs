use core::{assert_matches, error::Error, slice, time::Duration};
use std::path::{Path, PathBuf};

use nonempty_collections::nev;
use zirbana_machine::Machine;
use zirbana_service_manager::plan::{Action, Process};
use zirbana_service_manager::supervision::{OnChange, Reload, Scope, ServiceReload, Signal};
use zirbana_service_manager::{Control, File, FileState, ProcessState, Service, ServiceError, ServiceManager};
use zirbana_ssh_tests::Container;

use super::fixtures::{PARALLEL, manager, sleeper};
use crate::fixtures::{PREFIX, first};

// --- [VALUES] --------------------------------------------------------------------------

const LOGIN: &str = "/etc/example/login";

const JOURNAL: &str = "/var/lib/services/example.web.journal";

// --- [FIXTURES] ------------------------------------------------------------------------

fn logging_in(password: &str, on_change: OnChange) -> Service {
    Service { files: [(PathBuf::from(LOGIN), File { bytes: password.into(), mode: 0o640, on_change, .. })].into(), ..sleeper("web", Scope::System, "600") }
}

async fn set(services: &ServiceManager, service: &Service, password: Option<&str>) -> Result<FileState, ServiceError> {
    services.replace_file(&service.id, Path::new(LOGIN), |_| Ok::<_, ServiceError>(password.map(Into::into))).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_replaced_file_stays_outdated_until_the_process_that_read_the_former_one_is_gone() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = logging_in("first", OnChange::Restart);
    services.reconcile(PREFIX, slice::from_ref(&web), |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!(set(&services, &web, None).await?, FileState::Current);
    assert_eq!([set(&services, &web, Some("second")).await?, set(&services, &web, None).await?], [FileState::Outdated; 2], "an interrupted caller asks again");
    assert_eq!([container.exec(&["stat", "--printf=%a", LOGIN])?, container.exec(&["cat", LOGIN])?], ["640", "second"]);
    services.control(&web.id, Control::Restart).await?;
    assert_eq!(set(&services, &web, None).await?, FileState::Current);

    let next = logging_in("third", OnChange::Restart);
    assert_eq!(set(&services, &web, Some("third")).await?, FileState::Outdated);
    let plan = services.plan(PREFIX, slice::from_ref(&next)).await.map_err(first)?;
    assert_matches!(plan.changes().map(|change| &change.action).collect::<Vec<_>>().as_slice(), [Action::Update(update)] if matches!(update.process, Process::Restart { .. }));
    services.reconcile(PREFIX, slice::from_ref(&next), |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!(set(&services, &web, None).await?, FileState::Current);
    container.exec(&["touch", JOURNAL])?;
    assert_matches!(set(&services, &web, Some("fourth")).await, Err(ServiceError::Unfinished { service }) if service == web.id, "the change could still put the former file back");
    container.exec(&["rm", JOURNAL, LOGIN])?;
    assert_eq!(set(&services, &web, Some("fourth")).await?, FileState::Absent);
    Ok(())
}

#[tokio::test]
async fn a_reload_reads_a_replaced_file_without_a_restart_and_starts_nothing() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = Service { program: "/bin/sh".to_owned(), arguments: ["-c", "trap : USR1; while :; do sleep 0.1; done"].map(str::to_owned).into(), ..logging_in("first", OnChange::Reload) };
    services.reconcile(PREFIX, slice::from_ref(&web), |_| true, PARALLEL).await.map_err(first)?;
    let process = async || services.status(&web.id).await.map(|status| status.unwrap_or_default().process);
    let running = process().await?;
    assert_eq!(set(&services, &web, Some("second")).await?, FileState::Outdated);
    services.reload(&web.id, &ServiceReload::Program(Reload::Signal(Signal::Usr1)), Duration::from_secs(5)).await?;
    assert_eq!((set(&services, &web, None).await?, process().await?), (FileState::Current, running));
    services.control(&web.id, Control::Stop).await?;
    services.reload(&web.id, &ServiceReload::Program(Reload::Command(nev!["/usr/bin/true".to_owned()])), Duration::from_secs(5)).await?;
    assert_matches!(process().await?, ProcessState::NotLoaded | ProcessState::Ended(_));
    Ok(())
}
