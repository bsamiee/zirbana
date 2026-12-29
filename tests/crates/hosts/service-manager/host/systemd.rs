use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, pin::pin, slice};
use std::collections::BTreeSet;

use futures::StreamExt;
use nonempty_collections::nev;
use rstest::rstest;
use tokio::time::timeout;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_service_manager::plan::Action;
use zirbana_service_manager::supervision::{Check, Period, Restart, Scope, Signal, Stop};
use zirbana_service_manager::{
    Control, Folders, LogEntry, LogItem, LogQuery, LogSource, LogStart, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, Severity, Timing,
};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PARALLEL, PREFIX, actions, first, manager, sleeper};
use super::reconciliation::until_started;

// --- [FIXTURES] ------------------------------------------------------------------------

fn unready(scope: Scope, within: Duration) -> Service {
    let check = Check::Tcp(const { NonZero::new(9).unwrap() });
    Service { readiness: Some(Readiness::Check { check, within, runner: Vec::new() }), ..sleeper("web", scope, "700") }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_service_is_stopped_signalled_and_read_by_name() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let script = "trap 'echo hangup' HUP; printf '%05000d\\n' 0; echo '<4>started'; while :; do sleep 0.1; done";
    let [web, agent] = [("web", Scope::System), ("agent", Scope::User)].map(|(name, scope)| Service {
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), script.to_owned()],
        ..sleeper(name, scope, "")
    });
    services.reconcile(PREFIX, &[web.clone(), agent.clone()], PARALLEL).await.map_err(first)?;
    let both = LogSource::Services { ids: nev![web.id.clone(), agent.id.clone()], login: Some("trial".to_owned()) };
    let query = LogQuery { source: both, fields: ["_COMM".to_owned()].into(), start: LogStart::Last(20), follow: true };
    let mut written = services.logs(&query).await?;
    let announced = async {
        let mut writers = BTreeSet::new();
        while writers.len() < 2 {
            if let LogItem::Entry(LogEntry { message, service, fields, .. }) = written.next().await.ok_or("the journal ended")??
                && message == "started"
                && fields.get("_COMM").is_some_and(|command| command == "sh")
            {
                writers.extend(service);
            }
        }
        Ok::<_, Box<dyn Error>>(writers)
    };
    assert_eq!(timeout(Duration::from_secs(10), announced).await??, BTreeSet::from([web.id.clone(), agent.id]), "each entry names its service");
    let mut items = services.logs(&LogQuery { source: web.id.clone().into(), start: LogStart::Last(10), follow: true, .. }).await?;
    let mut seen = async |message: &str| {
        loop {
            match items.next().await.ok_or("the journal ended")?? {
                LogItem::Entry(entry) if entry.message == message => break Ok::<_, Box<dyn Error>>(entry),
                LogItem::Entry(_) => (),
                unexpected => break Err(format!("{unexpected:?}").into()),
            }
        }
    };
    timeout(Duration::from_secs(10), seen(&"0".repeat(5000))).await??;
    let started = timeout(Duration::from_secs(10), seen("started")).await??;
    assert_matches!(started, LogEntry { at: Some(_), severity: Some(Severity::Warning), pid: Some(_), .. });
    services.control(&web.id, Control::Signal(Signal::Hup)).await?;
    timeout(Duration::from_secs(10), seen("hangup")).await??;
    let unit = format!("{}.service", web.id.name);
    let shown = async |property: &str| {
        let shown = services.machine.exec(["systemctl", "show", "--value", "--property", property, &unit], &[], Privilege::User).await?;
        Ok::<_, Box<dyn Error>>(str::from_utf8(&shown)?.trim_end().to_owned())
    };
    services.control(&web.id, Control::Freeze).await?;
    let group = format!("/sys/fs/cgroup{}/cgroup.procs", shown("ControlGroup").await?);
    let halted = services.machine.exec(["cat", &group], &[], Privilege::User).await?;
    let halted = str::from_utf8(&halted)?.lines().map(str::parse).collect::<Result<BTreeSet<u32>, _>>()?;
    assert_eq!((shown("FreezerState").await?.as_str(), services.processes(&web.id).await?), ("frozen", halted));
    services.control(&web.id, Control::Thaw).await?;
    assert_eq!(shown("FreezerState").await?, "running");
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
async fn an_interrupted_change_stops_an_older_plan_and_a_user_unit_returns_with_the_next_login() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let waiting = unready(Scope::User, Duration::from_mins(5));
    let original = slice::from_ref(&waiting);
    let initial = services.observe(PREFIX, original).await.map_err(first)?;
    let stale = services.plan(PREFIX, original, &initial).map_err(first)?;
    let alternate = sleeper("web", Scope::System, "600");
    let system = services.plan(PREFIX, slice::from_ref(&alternate), &initial).map_err(first)?.of(|id| *id == alternate.id);
    let pending = until_started(&services, &waiting.id, services.apply(&stale, PARALLEL)).await?;

    let process = async |id: &ServiceId| services.status(id.scope, &id.name).await.map(|status| status.unwrap_or_default().process);
    assert_matches!(services.apply(&system, PARALLEL).await.map_err(first), Err(ServiceError::Interrupted { service }) if service == waiting.id);
    let other = sleeper("api", Scope::User, "600");
    let selected = |id: &ServiceId| *id == other.id;
    services.recover_selected(PREFIX, PARALLEL, selected).await.map_err(first)?;
    let wanted = slice::from_ref(&other);
    let plan = services.plan(PREFIX, wanted, &services.observe(PREFIX, wanted).await.map_err(first)?).map_err(first)?.of(selected);
    assert_eq!(plan.interrupted().next(), None, "the interrupted change belongs to {}", waiting.id);
    services.apply(&plan, PARALLEL).await.map_err(first)?;
    assert_matches!(process(&other.id).await?, ProcessState::Running { .. });
    assert_eq!(process(&waiting.id).await?, pending, "the interrupted service keeps its process");
    let stale = stale.of(|id| *id == waiting.id);
    assert_matches!(services.apply(&stale, PARALLEL).await.map_err(first), Err(ServiceError::Interrupted { service }) if service == waiting.id);

    let web = sleeper("web", Scope::User, "600");
    services.reconcile(PREFIX, slice::from_ref(&web), PARALLEL).await.map_err(first)?;
    container.exec(&["systemctl", "stop", "user@1000.service"])?;
    let next = manager(Machine::from(container.connect().await?)).await?;
    assert_matches!(next.status(Scope::User, &web.id.name).await?.unwrap_or_default().process, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_home_its_manager_does_not_read_gets_its_services_installed_and_reaches_none_of_another_home() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let own = manager(Machine::from(client)).await?;
    let web = sleeper("web", Scope::User, "600");
    own.reconcile(PREFIX, slice::from_ref(&web), PARALLEL).await.map_err(first)?;
    let process = async || own.status(Scope::User, &web.id.name).await.map(|status| status.unwrap_or_default().process);
    let running = process().await?;
    assert_matches!(running, ProcessState::Running { .. });

    let home = own.home.join("other");
    let user = Folders { state: home.join("services"), programs: home.join("programs"), logs: home.join("logs"), working: home.clone() };
    let (other, export) = (ServiceManager { home, user, ..own.clone() }, [sleeper("export", Scope::User, "600")]);
    other.reconcile(PREFIX, &export, PARALLEL).await.map_err(first)?;
    let settled = other.plan(PREFIX, &export, &other.observe(PREFIX, &export).await.map_err(first)?).map_err(first)?;
    assert_eq!((actions(&settled), process().await?), (vec![Action::Unchanged], running));
    let [export] = export;
    assert_matches!(other.control(&export.id, Control::Restart).await, Err(ServiceError::Offline { .. }));
    Ok(())
}

#[tokio::test]
async fn a_change_that_loses_its_connection_is_reverted_through_a_new_one() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = sleeper("web", Scope::System, "600");
    services.reconcile(PREFIX, slice::from_ref(&web), PARALLEL).await.map_err(first)?;
    let waiting = unready(Scope::System, Duration::from_mins(5));
    let mut changing = pin!(services.reconcile(PREFIX, slice::from_ref(&waiting), PARALLEL));
    until_started(&services, &waiting.id, changing.as_mut()).await?;
    container.exec(&["pkill", "--oldest", "--full", "^sshd-session: trial"])?;
    let failed = timeout(Duration::from_secs(20), changing).await?;
    assert!(failed.is_err() && services.machine.is_disconnected(), "{failed:?}");
    let next = manager(Machine::from(container.connect().await?)).await?;
    let observed = next.observe(PREFIX, slice::from_ref(&web)).await.map_err(first)?;
    let plan = next.plan(PREFIX, slice::from_ref(&web), &observed).map_err(first)?;
    assert_eq!((plan.interrupted().count(), actions(&plan)), (0, vec![Action::Unchanged]));
    Ok(())
}

#[tokio::test]
async fn a_run_missed_while_the_machine_was_off_starts_with_its_timer_and_ends_after_its_time() -> Result<(), Box<dyn Error>> {
    const MISSED: &str = r#"systemctl stop "$1" && touch -d '8 days ago' "/var/lib/systemd/timers/stamp-$1" && systemctl start "$1""#;
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let weekly = Timing::Interval(const { Period::from_mins(7 * 24 * 60).unwrap() });
    let export = Service {
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), "trap : TERM; while :; do sleep 0.1; done".to_owned()],
        restart: Restart::Never,
        schedule: Some(Schedule { timing: weekly, within: Duration::from_secs(2) }),
        stop: Stop { signal: None, within: Duration::from_secs(1) },
        ..sleeper("export", Scope::System, "")
    };
    services.reconcile(PREFIX, slice::from_ref(&export), PARALLEL).await.map_err(first)?;
    let process = async || services.status(Scope::System, &export.id.name).await.map(|status| status.unwrap_or_default().process);
    assert_eq!(process().await?, ProcessState::NotLoaded, "nothing was missed yet");
    container.exec(&["sh", "-c", MISSED, "sh", &format!("{}.timer", export.id.name)])?;
    let ended = async {
        while !matches!(process().await?, ProcessState::Running { .. }) {}
        services.wait_until_ended(&export.id).await
    };
    assert_eq!(timeout(Duration::from_secs(20), ended).await??.process, ProcessState::Ended(ExitStatus::Signalled(9)));
    Ok(())
}

#[rstest]
#[case::before_its_command("ExecStartPre", "step\nrun")]
#[case::after_its_command("ExecStop", "run\nstep")]
#[tokio::test]
async fn a_run_has_ended_once_its_unit_is_done_with_what_belongs_to_it(#[case] setting: &str, #[case] steps: &str) -> Result<(), Box<dyn Error>> {
    const STEPS: &str = "/tmp/steps";
    const BEGIN: &str = r#"mkdir "$1.d" && printf %s "$2" > "$1.d/slow.conf" && systemctl daemon-reload && systemctl start --no-block "${1##*/}""#;
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let export = Service {
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), format!("echo run >> {STEPS}")],
        restart: Restart::Never,
        schedule: Some(HOURLY),
        ..sleeper("export", Scope::System, "")
    };
    services.reconcile(PREFIX, slice::from_ref(&export), PARALLEL).await.map_err(first)?;
    let slow = format!("[Service]\n{setting}=/bin/sh -c 'sleep 2; echo step >> {STEPS}'\n");
    container.exec(&["sh", "-c", BEGIN, "sh", "/etc/systemd/system/example.export.service", &slow])?;
    timeout(Duration::from_secs(20), services.wait_until_ended(&export.id)).await??;
    assert_eq!(container.exec(&["cat", STEPS])?, steps);
    Ok(())
}

#[tokio::test]
async fn a_schedule_and_a_service_take_over_a_name_from_each_other() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let daemon = sleeper("export", Scope::System, "600");
    let timer = Service { program: "/usr/bin/true".to_owned(), arguments: Vec::new(), restart: Restart::Never, schedule: Some(HOURLY), ..daemon.clone() };
    let status = async || services.status(Scope::System, &daemon.id.name).await.map(Option::unwrap_or_default);
    for (wanted, next) in [(&timer, &daemon), (&daemon, &timer), (&timer, &daemon)] {
        services.reconcile(PREFIX, slice::from_ref(wanted), PARALLEL).await.map_err(first)?;
        let held = status().await?;
        assert_eq!((held.is_active(), held.next.is_some(), matches!(held.process, ProcessState::Running { .. })), (true, wanted.schedule.is_some(), wanted.schedule.is_none()), "{held:?}");
        let observed = services.observe(PREFIX, slice::from_ref(next)).await.map_err(first)?;
        assert_eq!(services.compare(next, &observed)?.enabled, held.enabled, "the installed unit still starts at boot");
    }
    for (action, enabled, is_active) in [(Control::Disable, false, true), (Control::Enable, true, true), (Control::Stop, true, false)] {
        services.control(&timer.id, action).await?;
        let held = status().await?;
        assert_eq!((held.enabled, held.is_active()), (Some(enabled), is_active), "{action:?} reaches the schedule");
    }
    Ok(())
}

#[tokio::test]
async fn a_service_removes_itself_at_the_first_start_without_the_path_it_depends_on() -> Result<(), Box<dyn Error>> {
    const ANCHOR: &str = "/tmp/anchor";
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    container.exec(&["touch", ANCHOR])?;
    let export = Service {
        program: "/usr/bin/touch".to_owned(),
        arguments: vec!["/tmp/exported".to_owned()],
        environment: [("REGION".to_owned(), "west".to_owned())].into(),
        restart: Restart::Never,
        schedule: Some(HOURLY),
        while_exists: Some(ANCHOR.into()),
        ..sleeper("export", Scope::System, "")
    };
    services.reconcile(PREFIX, slice::from_ref(&export), PARALLEL).await.map_err(first)?;
    services.control(&export.id, Control::Start).await?;
    container.exec(&["rm", "/tmp/exported", ANCHOR])?;
    let observed = services.observe(PREFIX, slice::from_ref(&export)).await.map_err(first)?;
    assert_eq!(actions(&services.plan(PREFIX, slice::from_ref(&export), &observed).map_err(first)?), [Action::Unchanged], "it stays until it starts again");

    drop(services.control(&export.id, Control::Start).await);
    let left = async {
        loop {
            let remains = services.observe(PREFIX, &[]).await.map_err(first)?;
            if remains.services.is_empty() && remains.files.keys().all(|path| path.extension().is_some_and(|kind| kind == "lock")) {
                break Ok::<_, ServiceError>(());
            }
        }
    };
    timeout(Duration::from_secs(10), left).await??;
    assert!(container.exec(&["test", "-e", "/tmp/exported"]).is_err(), "the program does not run without its path");
    Ok(())
}
