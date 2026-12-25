use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::StreamExt;
use nonempty_collections::NEVec;
use rstest::rstest;
use tokio::time::timeout;
use zirbana_machine::Machine;
use zirbana_service_manager::plan::Action;
use zirbana_service_manager::supervision::{Check, Restart, Scope, Signal, Stop};
use zirbana_service_manager::{Control, Folders, LogEntry, LogStart, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, Severity};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

const PREFIX: &str = "example.";

const ONE: NonZero<usize> = NonZero::<usize>::MIN;

async fn manager(machine: Machine) -> Result<ServiceManager, Box<dyn Error>> {
    let home = machine.home().await?;
    let folders = |root: PathBuf| Folders { state: root.join("services"), programs: root.join("programs"), logs: root.join("logs"), working: root };
    machine.exec(["mkdir", "-p", "/tmp/example"], b"", Scope::User.into()).await?;
    Ok(ServiceManager::new(machine, home.clone(), folders(home), folders(PathBuf::from("/var/lib"))))
}

fn sleeper(scope: Scope, seconds: &str) -> Service {
    Service {
        id: ServiceId::new(format!("{PREFIX}web"), scope),
        program: "/usr/bin/sleep".to_owned(),
        arguments: vec![seconds.to_owned()],
        working_directory: Some(PathBuf::from("/tmp")),
        restart: Restart::Always,
        stop: Stop { signal: None, within: Duration::from_secs(5) },
        ..
    }
}

fn unready(scope: Scope, within: Duration) -> Service {
    let check = Check::Tcp(const { NonZero::new(9).unwrap() });
    Service { readiness: Some(Readiness::Check { check, within, runner: Vec::new() }), ..sleeper(scope, "700") }
}

async fn converge(services: &ServiceManager, wanted: &[Service]) -> Result<Vec<Action>, NEVec<ServiceError>> {
    services.recover(PREFIX, ONE).await?;
    let plan = services.plan(PREFIX, wanted, &services.observe(PREFIX, wanted).await?)?;
    services.apply(&plan, ONE).await?;
    Ok(plan.stages().flatten().map(|change| change.action.clone()).collect())
}

fn first(failures: NEVec<ServiceError>) -> ServiceError { Vec::from(failures).swap_remove(0) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::user(Scope::User)]
#[case::system(Scope::System)]
#[tokio::test]
async fn a_unit_starts_once_returns_from_drift_and_a_failed_change_and_leaves_nothing(#[case] scope: Scope) -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = sleeper(scope, "600");
    let status = async || services.status(scope, &web.id.name).await.map(|status| status.unwrap_or_default().process);
    let unit = services.unit_path(&web.id, web.start);
    let written = async || services.machine.read(&unit, scope.into()).await;

    assert_matches!(converge(&services, core::slice::from_ref(&web)).await.map_err(first)?.as_slice(), [Action::Start(_)]);
    let running = status().await?;
    assert_matches!(running, ProcessState::Running { .. });
    assert_eq!(converge(&services, core::slice::from_ref(&web)).await.map_err(first)?, [Action::Unchanged]);
    assert_eq!(status().await?, running, "a second apply leaves the process alone");

    let installed = written().await?;
    container.exec(&["sed", "--in-place", "s/600/500/", unit.to_str().ok_or("the unit path is text")?])?;
    assert_matches!(converge(&services, core::slice::from_ref(&web)).await.map_err(first)?.as_slice(), [Action::Restart(_)]);
    assert_eq!(written().await?, installed);

    let refused = converge(&services, &[unready(scope, Duration::from_secs(1))]).await.map_err(first);
    assert_matches!(refused, Err(ServiceError::NotReady { .. }));
    assert_eq!(written().await?, installed, "the failed change returned the former unit");
    assert_matches!(status().await?, ProcessState::Running { .. });
    assert_eq!(converge(&services, core::slice::from_ref(&web)).await.map_err(first)?, [Action::Unchanged]);

    assert_matches!(converge(&services, &[]).await.map_err(first)?.as_slice(), [Action::Remove(_)]);
    assert_eq!((status().await?, written().await?), (ProcessState::NotLoaded, None));
    assert_eq!(converge(&services, &[]).await.map_err(first)?, []);
    assert_eq!(container.exec(&["ls", "/var/lib/systemd/linger"])?, "", "no login setting changed");
    Ok(())
}

#[tokio::test]
async fn a_service_is_stopped_signalled_and_read_by_name() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let script = "trap 'echo hangup' HUP; printf '%05000d\\n' 0; echo '<4>started'; while :; do sleep 0.1; done";
    let web = Service { program: "/bin/sh".to_owned(), arguments: vec!["-c".to_owned(), script.to_owned()], ..sleeper(Scope::System, "") };
    converge(&services, core::slice::from_ref(&web)).await.map_err(first)?;
    let mut lines = services.logs(&web.id, &LogStart::Last(10), true).await?;
    let mut seen = async |message: &str| {
        loop {
            let entry = lines.next().await.ok_or("the journal ended")??;
            if entry.message == message {
                break Ok::<_, Box<dyn Error>>(entry);
            }
        }
    };
    timeout(Duration::from_secs(10), seen(&"0".repeat(5000))).await??;
    let started = timeout(Duration::from_secs(10), seen("started")).await??;
    assert_matches!(started, LogEntry { at: Some(_), severity: Some(Severity::Warning), pid: Some(_), .. });
    services.control(&web.id, Control::Signal(Signal::Hup)).await?;
    timeout(Duration::from_secs(10), seen("hangup")).await??;
    let process = async || services.status(Scope::System, &web.id.name).await.map(|status| status.unwrap_or_default().process);
    let running = process().await?;
    services.control(&web.id, Control::Restart).await?;
    assert_ne!(process().await?, running);
    services.control(&web.id, Control::Stop).await?;
    assert_matches!(process().await?, ProcessState::NotLoaded | ProcessState::Ended(_));
    services.control(&web.id, Control::Start).await?;
    assert_matches!(process().await?, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn an_abandoned_change_is_settled_and_a_user_unit_returns_with_the_next_login() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = sleeper(Scope::User, "600");
    converge(&services, core::slice::from_ref(&web)).await.map_err(first)?;
    let waiting = [unready(Scope::User, Duration::from_mins(5))];
    let stale = services.plan(PREFIX, &waiting, &services.observe(PREFIX, &waiting).await.map_err(first)?).map_err(first)?;
    let abandoned = timeout(Duration::from_secs(3), converge(&services, &waiting)).await;
    assert_matches!(abandoned, Err(_), "the change was dropped while it waited");
    assert_matches!(services.apply(&stale, ONE).await.map_err(first), Err(ServiceError::Interrupted { .. }), "a plan made before the interruption finds it");
    let observed = services.observe(PREFIX, &[]).await.map_err(first)?;
    assert_eq!(services.plan(PREFIX, &[], &observed).map_err(first)?.interrupted().count(), 1);
    assert_eq!(converge(&services, core::slice::from_ref(&web)).await.map_err(first)?, [Action::Unchanged], "recovery returned the former unit");

    container.exec(&["systemctl", "stop", "user@1000.service"])?;
    let next = manager(Machine::from(container.connect().await?)).await?;
    assert_matches!(next.status(Scope::User, &web.id.name).await?.unwrap_or_default().process, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_change_that_loses_its_connection_is_reverted_through_a_new_one() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = sleeper(Scope::System, "600");
    converge(&services, core::slice::from_ref(&web)).await.map_err(first)?;
    let waiting = unready(Scope::System, Duration::from_mins(5));
    let losing = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        container.exec(&["pkill", "--oldest", "--full", "^sshd-session: trial"])
    };
    let (failed, ended) = timeout(Duration::from_secs(20), async { tokio::join!(converge(&services, core::slice::from_ref(&waiting)), losing) }).await?;
    ended?;
    assert!(failed.is_err() && services.machine.is_disconnected(), "{failed:?}");
    let next = manager(Machine::from(container.connect().await?)).await?;
    let observed = next.observe(PREFIX, core::slice::from_ref(&web)).await.map_err(first)?;
    let plan = next.plan(PREFIX, core::slice::from_ref(&web), &observed).map_err(first)?;
    assert_eq!((plan.interrupted().count(), plan.stages().flatten().map(|change| change.action.clone()).collect::<Vec<_>>()), (0, vec![Action::Unchanged]));
    Ok(())
}

#[tokio::test]
async fn a_timer_is_armed_once_and_removed_with_its_units() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let id = ServiceId::new(format!("{PREFIX}export"), Scope::System);
    let timer = Service {
        id: id.clone(),
        program: "/usr/bin/true".to_owned(),
        environment: BTreeMap::from([("REGION".to_owned(), "west".to_owned())]),
        schedule: Some(Schedule::Interval(Duration::from_hours(1))),
        background: true,
        ..
    };
    let reconcile = async |wanted: &[Service]| {
        services.reconcile(&id.name, wanted, ONE).await.map_err(first)?;
        let settled = services.plan(&id.name, wanted, &services.observe(&id.name, wanted).await.map_err(first)?).map_err(first)?;
        Ok::<_, ServiceError>(settled.stages().flatten().map(|change| change.action.clone()).collect::<Vec<_>>())
    };
    assert_eq!(reconcile(core::slice::from_ref(&timer)).await?, [Action::Unchanged]);
    let armed = services.status(Scope::System, &id.name).await?.ok_or("systemd runs in the container")?;
    assert!(armed.is_active() && armed.enabled == Some(true) && armed.next.is_some(), "{armed:?}");
    for (action, enabled) in [(Control::Disable, false), (Control::Enable, true)] {
        services.control(&id, action).await?;
        assert_eq!(services.status(Scope::System, &id.name).await?.unwrap_or_default().enabled, Some(enabled), "{action:?} reaches the timer");
    }
    services.control(&id, Control::Stop).await?;
    assert!(!services.status(Scope::System, &id.name).await?.unwrap_or_default().is_active(), "a stopped service runs no longer on its schedule");
    assert_eq!(reconcile(core::slice::from_ref(&timer)).await?, [Action::Unchanged]);
    let daemon = Service { schedule: None, background: false, program: "/usr/bin/sleep".to_owned(), arguments: vec!["600".to_owned()], ..timer.clone() };
    assert_eq!(reconcile(core::slice::from_ref(&daemon)).await?, [Action::Unchanged]);
    assert_matches!(services.status(Scope::System, &id.name).await?.unwrap_or_default().process, ProcessState::Running { .. }, "a service took over the timer's name");
    assert_eq!(reconcile(core::slice::from_ref(&timer)).await?, [Action::Unchanged]);
    let armed = services.status(Scope::System, &id.name).await?.unwrap_or_default();
    assert!(armed.is_active() && armed.next.is_some() && !matches!(armed.process, ProcessState::Running { .. }), "{armed:?}");
    assert_eq!(reconcile(&[]).await?, []);
    assert!(!services.status(Scope::System, &id.name).await?.unwrap_or_default().is_active(), "no timer stays behind");
    Ok(())
}
