use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, pin::pin, slice};
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt};
use nonempty_collections::nev;
use rstest::rstest;
use tokio::time::{sleep, timeout};
use zirbana_machine::Machine;
use zirbana_service_manager::plan::Change;
use zirbana_service_manager::supervision::{Check, OnChange, Period, Restart, Scope, ServiceReload, Signal, Stop};
use zirbana_service_manager::{
    Control, File, Folders, LogEntry, LogItem, LogQuery, LogSource, LogStart, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, Severity, Timing, Trigger,
};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PARALLEL, changed, checked, manager, sleeper};
use super::reconciliation::{PAUSE, until_started};
use crate::fixtures::{PREFIX, first};

// --- [FIXTURES] ------------------------------------------------------------------------

fn unready(scope: Scope, within: Duration) -> Service {
    let check = Check::Tcp(const { NonZero::new(9).unwrap() });
    Service { trigger: checked(Readiness::Check { check, within, runner: Vec::new() }), ..sleeper("web", scope, "700") }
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
    services.reconcile(PREFIX, &[web.clone(), agent.clone()], |_| true, PARALLEL).await.map_err(first)?;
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
    let mut logged = async |message: &str| {
        loop {
            match items.next().await.ok_or("the journal ended")?? {
                LogItem::Entry(entry) if entry.message == message => break Ok::<_, Box<dyn Error>>(entry),
                LogItem::Entry(_) => (),
                unexpected => break Err(format!("{unexpected:?}").into()),
            }
        }
    };
    timeout(Duration::from_secs(10), logged(&"0".repeat(5000))).await??;
    let started = timeout(Duration::from_secs(10), logged("started")).await??;
    assert_matches!(started, LogEntry { at: Some(_), severity: Some(Severity::Warning), pid: Some(_), .. });
    services.control(&web.id, Control::Signal(Signal::Hup)).await?;
    timeout(Duration::from_secs(10), logged("hangup")).await??;
    let unit = format!("{}.service", web.id.name);
    let since = LogStart::Since(started.at.ok_or("an entry has its time")?);
    let query = LogQuery { source: LogSource::Matches(nev![("_SYSTEMD_UNIT".to_owned(), unit.clone())]), start: since, .. };
    let written = services.logs(&query).await?.try_collect::<Vec<_>>().await?;
    let together = written.iter().map_while(|item| if let LogItem::Entry(entry) = item { Some(entry) } else { None }).take_while(|entry| entry.at == started.at);
    let together = together.map(|entry| (entry.message.as_str(), entry.service.as_ref())).collect::<Vec<_>>();
    assert!(together.contains(&("started", None)), "it begins with the entries of that time, as the journal gives those it receives together the same: {together:?}");
    let shown = async |property: &str| {
        let shown = services.machine.exec(["systemctl", "show", "--value", "--property", property, &unit]).await?;
        Ok::<_, Box<dyn Error>>(str::from_utf8(&shown)?.trim_end().to_owned())
    };
    services.control(&web.id, Control::Freeze).await?;
    let group = format!("/sys/fs/cgroup{}/cgroup.procs", shown("ControlGroup").await?);
    let halted = services.machine.exec(["cat", &group]).await?;
    let halted = str::from_utf8(&halted)?.lines().map(str::parse).collect::<Result<BTreeSet<u32>, _>>()?;
    assert_eq!((shown("FreezerState").await?.as_str(), services.processes(&web.id).await?), ("frozen", halted));
    services.control(&web.id, Control::Thaw).await?;
    assert_eq!(shown("FreezerState").await?, "running");
    let process = async || services.status(&web.id).await.map(|status| status.unwrap_or_default().process);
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
async fn a_service_left_out_of_a_run_keeps_its_interrupted_change_and_a_user_unit_returns_with_the_next_login() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let declared = [unready(Scope::User, Duration::from_mins(5)), sleeper("api", Scope::User, "600")];
    let [waiting, other] = &declared;
    let pending = until_started(&services, &waiting.id, services.reconcile(PREFIX, slice::from_ref(waiting), |_| true, PARALLEL)).await?;
    services.reconcile(PREFIX, &declared, |id| *id == other.id, PARALLEL).await.map_err(first)?;
    let process = async |id: &ServiceId| services.status(id).await.map(|status| status.unwrap_or_default().process);
    assert_matches!(process(&other.id).await?, ProcessState::Running { .. });
    assert_eq!(process(&waiting.id).await?, pending, "the interrupted service keeps its process");
    assert_eq!(services.plan(PREFIX, &declared).await.map_err(first)?.interrupted().collect::<Vec<_>>(), [&waiting.id]);

    let web = sleeper("web", Scope::User, "600");
    services.reconcile(PREFIX, slice::from_ref(&web), |_| true, PARALLEL).await.map_err(first)?;
    container.exec(&["systemctl", "stop", "user@1000.service"])?;
    let next = manager(Machine::from(container.connect().await?)).await?;
    assert_matches!(next.status(&web.id).await?.unwrap_or_default().process, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_home_its_manager_does_not_read_gets_its_services_installed_and_reaches_none_of_another_home() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let own = manager(Machine::from(client)).await?;
    let web = sleeper("web", Scope::User, "600");
    own.reconcile(PREFIX, slice::from_ref(&web), |_| true, PARALLEL).await.map_err(first)?;
    let process = async || own.status(&web.id).await.map(|status| status.unwrap_or_default().process);
    let running = process().await?;
    assert_matches!(running, ProcessState::Running { .. });

    let home = own.home.join("other");
    let user = Folders { state: home.join("services"), programs: home.join("programs"), logs: home.join("logs"), working: home.clone() };
    let (other, export) = (ServiceManager { home, user, ..own.clone() }, [sleeper("export", Scope::User, "600")]);
    other.reconcile(PREFIX, &export, |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!((changed(&other, PREFIX, &export).await?, process().await?), (Vec::new(), running));
    let [export] = export;
    assert_matches!(other.control(&export.id, Control::Restart).await, Err(ServiceError::Offline { .. }));
    Ok(())
}

#[tokio::test]
async fn a_change_that_loses_its_connection_is_reverted_through_a_new_one() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = sleeper("web", Scope::System, "600");
    services.reconcile(PREFIX, slice::from_ref(&web), |_| true, PARALLEL).await.map_err(first)?;
    let waiting = unready(Scope::System, Duration::from_mins(5));
    let mut changing = pin!(services.reconcile(PREFIX, slice::from_ref(&waiting), |_| true, PARALLEL));
    until_started(&services, &waiting.id, changing.as_mut()).await?;
    container.exec(&["pkill", "--oldest", "--full", "^sshd-session: trial"])?;
    let failed = timeout(Duration::from_secs(20), changing).await?;
    assert!(failed.is_err() && services.machine.is_disconnected(), "{failed:?}");
    let next = manager(Machine::from(container.connect().await?)).await?;
    let plan = next.plan(PREFIX, slice::from_ref(&web)).await.map_err(first)?;
    assert_eq!((plan.interrupted().count(), plan.changes().count()), (0, 0), "{plan:?}");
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
        trigger: Trigger::Schedule { schedule: Schedule { timing: weekly, within: Duration::from_secs(2) }, .. },
        stop: Stop { signal: None, within: Duration::from_secs(1) },
        ..sleeper("export", Scope::System, "")
    };
    services.reconcile(PREFIX, slice::from_ref(&export), |_| true, PARALLEL).await.map_err(first)?;
    let process = async || services.status(&export.id).await.map(|status| status.unwrap_or_default().process);
    assert_eq!(process().await?, ProcessState::NotLoaded, "nothing was missed yet");
    container.exec(&["sh", "-c", MISSED, "sh", &format!("{}.timer", export.id.name)])?;
    let ended = async {
        while !matches!(process().await?, ProcessState::Running { .. }) {
            sleep(PAUSE).await;
        }
        services.wait_until_ended(&export.id).await
    };
    assert_eq!(timeout(Duration::from_secs(20), ended).await??.process, ProcessState::Ended(ExitStatus::Signalled(9)));
    Ok(())
}

#[tokio::test]
async fn a_run_has_ended_once_its_unit_is_done_with_what_belongs_to_it() -> Result<(), Box<dyn Error>> {
    const STEPS: &str = "/tmp/steps";
    const SLOW: &str = "[Service]\nExecStartPre=/bin/sh -c 'sleep 2; echo before >> /tmp/steps'\nExecStop=/bin/sh -c 'sleep 2; echo after >> /tmp/steps'\n";
    const BEGIN: &str = r#"mkdir "$1.d" && printf %s "$2" > "$1.d/slow.conf" && systemctl daemon-reload && systemctl start --no-block "${1##*/}""#;
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let export = Service {
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), format!("echo run >> {STEPS}")],
        trigger: Trigger::Schedule { schedule: HOURLY, .. },
        ..sleeper("export", Scope::System, "")
    };
    services.reconcile(PREFIX, slice::from_ref(&export), |_| true, PARALLEL).await.map_err(first)?;
    container.exec(&["sh", "-c", BEGIN, "sh", "/etc/systemd/system/example.export.service", SLOW])?;
    timeout(Duration::from_secs(20), services.wait_until_ended(&export.id)).await??;
    assert_eq!(container.exec(&["cat", STEPS])?, "before\nrun\nafter");
    Ok(())
}

#[rstest]
#[case::ended_by_the_signal("touch /tmp/armed; exec sleep 600", ExitStatus::Signalled(15))]
#[case::ended_by_itself_at_the_signal("trap 'exit 7' TERM; touch /tmp/armed; while :; do sleep 0.1; done", ExitStatus::Exited(7))]
#[tokio::test]
async fn a_stopped_run_tells_its_end_which_systemd_forgets(#[case] script: &str, #[case] want: ExitStatus) -> Result<(), Box<dyn Error>> {
    const BEGIN: &str = "systemctl start --no-block example.export.service && until test -e /tmp/armed; do sleep 0.1; done";
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let export =
        Service { program: "/bin/sh".to_owned(), arguments: vec!["-c".to_owned(), script.to_owned()], trigger: Trigger::Schedule { schedule: HOURLY, .. }, ..sleeper("export", Scope::System, "") };
    services.reconcile(PREFIX, slice::from_ref(&export), |_| true, PARALLEL).await.map_err(first)?;
    container.exec(&["sh", "-c", BEGIN])?;
    let ended = services.stop(&export.id).await?;
    assert_eq!((ended.process, ended.exited_at.is_some(), ended.is_active()), (ProcessState::Ended(want), true, false), "{ended:?}");
    Ok(())
}

#[tokio::test]
async fn a_program_that_notifies_is_awaited_reloaded_and_restarted_after_a_silence() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &str = "
        trap 'systemd-notify --reloading; sleep 1; cat /etc/shop/word > /tmp/taken; systemd-notify --ready' HUP
        sleep 1; cat /etc/shop/word > /tmp/taken; systemd-notify --ready
        until test -e /tmp/silent; do systemd-notify WATCHDOG=1; sleep 0.2; done
        rm /tmp/silent; exec sleep 600";
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let relay = |word: &str| Service {
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), PROGRAM.to_owned()],
        files: [("/etc/shop/word".into(), File { bytes: word.as_bytes().to_vec(), on_change: OnChange::Reload, .. })].into(),
        trigger: Trigger::Continuous {
            restart: Restart::OnFailure,
            readiness: Some(Readiness::Notify { within: Duration::from_secs(10) }),
            watchdog: Some(Duration::from_secs(3)),
            reload: ServiceReload::Notify,
            ..
        },
        ..sleeper("relay", Scope::System, "")
    };
    let id = relay("").id;
    let process = async || services.status(&id).await.map(|status| status.unwrap_or_default().process);
    let applied = async |word: &str| {
        services.reconcile(PREFIX, &[relay(word)], |_| true, PARALLEL).await.map_err(first)?;
        Ok::<_, Box<dyn Error>>((container.exec(&["cat", "/tmp/taken"])?, process().await?))
    };
    let (started, running) = applied("first").await?;
    assert_eq!((started.as_str(), applied("second").await?), ("first", ("second".to_owned(), running)), "each run waits until the program took its file, and a reload keeps the process");
    container.exec(&["touch", "/tmp/silent"])?;
    let restarted = async {
        while !matches!(process().await?, next @ ProcessState::Running { .. } if next != running) {
            sleep(PAUSE).await;
        }
        Ok::<_, ServiceError>(())
    };
    timeout(Duration::from_secs(30), restarted).await??;
    Ok(())
}

#[tokio::test]
async fn a_schedule_and_a_service_take_over_a_name_from_each_other() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let daemon = sleeper("export", Scope::System, "600");
    let timer = Service { program: "/usr/bin/true".to_owned(), arguments: Vec::new(), trigger: Trigger::Schedule { schedule: HOURLY, .. }, ..daemon.clone() };
    let status = async || services.status(&daemon.id).await.map(Option::unwrap_or_default);
    for (declared, next) in [(&timer, &daemon), (&daemon, &timer), (&timer, &daemon)] {
        services.reconcile(PREFIX, slice::from_ref(declared), |_| true, PARALLEL).await.map_err(first)?;
        let observed = status().await?;
        assert_eq!(
            (observed.is_active(), observed.next.is_some(), matches!(observed.process, ProcessState::Running { .. })),
            (true, declared.trigger.schedule().is_some(), declared.trigger.schedule().is_none()),
            "{observed:?}"
        );
        let plan = services.plan(PREFIX, slice::from_ref(next)).await.map_err(first)?;
        assert_eq!(plan.changes().find_map(Change::comparison).map(|comparison| comparison.enabled), Some(observed.enabled), "the installed unit still starts at boot");
    }
    for (action, enabled, is_active) in [(Control::Disable, false, true), (Control::Enable, true, true), (Control::Stop, true, false)] {
        services.control(&timer.id, action).await?;
        let observed = status().await?;
        assert_eq!((observed.enabled, observed.is_active()), (Some(enabled), is_active), "{action:?} reaches the schedule");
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
        trigger: Trigger::Schedule { schedule: HOURLY, .. },
        while_exists: Some(ANCHOR.into()),
        ..sleeper("export", Scope::System, "")
    };
    services.reconcile(PREFIX, slice::from_ref(&export), |_| true, PARALLEL).await.map_err(first)?;
    services.control(&export.id, Control::Start).await?;
    container.exec(&["rm", "/tmp/exported", ANCHOR])?;
    assert_eq!(changed(&services, PREFIX, slice::from_ref(&export)).await?, [], "it stays until it starts again");

    drop(services.control(&export.id, Control::Start).await);
    let left = async {
        loop {
            let remains = services.observe(PREFIX, &[]).await.map_err(first)?;
            if remains.services.is_empty() && remains.files.keys().all(|path| path.extension().is_some_and(|kind| kind == "lock")) {
                break Ok::<_, ServiceError>(());
            }
            sleep(PAUSE).await;
        }
    };
    timeout(Duration::from_secs(10), left).await??;
    assert!(container.exec(&["test", "-e", "/tmp/exported"]).is_err(), "the program does not run without its path");
    Ok(())
}
