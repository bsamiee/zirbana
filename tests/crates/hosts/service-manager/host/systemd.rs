use core::error::Error;
use core::time::Duration;
use core::{assert_matches, pin::pin, slice};
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt};
use nonempty_collections::nev;
use rstest::rstest;
use tokio::time::timeout;
use zirbana_service_manager::supervision::{OnChange, Period, Restart, Scope, ServiceReload, Signal, Stop};
use zirbana_service_manager::{Control, File, LogEntry, LogItem, LogQuery, LogSource, LogStart, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceManager, Severity, Timing, Trigger};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{DEADLINE, PARALLEL, apply, changed, manager, process, sleeper, start, system, unready, until, until_started};
use crate::fixtures::{HOURLY, PREFIX, first, folders};

// --- [FIXTURES] ------------------------------------------------------------------------

fn scripted(name: &str, script: &str) -> Service { Service { program: "/bin/sh".to_owned(), arguments: vec!["-c".to_owned(), script.to_owned()], ..sleeper(name, Scope::System, "") } }

fn exporting(script: &str) -> Service { Service { trigger: Trigger::Schedule { schedule: HOURLY, .. }, ..scripted("export", script) } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_service_is_read_by_its_name_in_the_journal() -> Result<(), Box<dyn Error>> {
    let (_container, services) = start().await?;
    let web = scripted("web", "trap 'echo hangup' HUP; printf '%05000d\\n' 0; echo '<4>started'; while :; do sleep 0.1; done");
    let agent = Service { id: sleeper("agent", Scope::User, "").id, ..web.clone() };
    apply(&services, &[web.clone(), agent.clone()]).await?;
    let both = LogSource::Services { ids: nev![web.id.clone(), agent.id.clone()], login: Some("trial".to_owned()) };
    let written = services.logs(&LogQuery { source: both, fields: ["_COMM".to_owned()].into(), start: LogStart::Last(20), follow: true }).await?;
    let writers = written.try_filter_map(async |item| {
        Ok(match item {
            LogItem::Entry(LogEntry { message, service, fields, .. }) if message == "started" && fields.get("_COMM").is_some_and(|command| command == "sh") => service,
            LogItem::Entry(_) | LogItem::Gap | LogItem::Unreadable { .. } => None,
        })
    });
    let writers = timeout(DEADLINE, writers.take(2).try_collect::<BTreeSet<_>>()).await??;
    assert_eq!(writers, [web.id.clone(), agent.id].into(), "each entry names its service");

    let mut items = services.logs(&LogQuery { source: web.id.clone().into(), start: LogStart::Last(10), follow: true, .. }).await?;
    let mut logged = async |message: &str| {
        loop {
            match items.next().await.ok_or("the journal ended")?? {
                LogItem::Entry(entry) if entry.message == message => break Ok::<_, Box<dyn Error>>(entry),
                LogItem::Entry(_) => (),
                unexpected @ (LogItem::Gap | LogItem::Unreadable { .. }) => break Err(format!("{unexpected:?}").into()),
            }
        }
    };
    timeout(DEADLINE, logged(&"0".repeat(5000))).await??;
    let started = timeout(DEADLINE, logged("started")).await??;
    assert_matches!(started, LogEntry { at: Some(_), severity: Some(Severity::Warning), pid: Some(_), .. });
    services.control(&web.id, Control::Signal(Signal::Hup)).await?;
    timeout(DEADLINE, logged("hangup")).await??;

    let since = LogStart::Since(started.at.ok_or("an entry has its time")?);
    let query = LogQuery { source: LogSource::Matches(nev![("_SYSTEMD_UNIT".to_owned(), "example.web.service".to_owned())]), start: since, .. };
    let written = services.logs(&query).await?.try_collect::<Vec<_>>().await?;
    let together = written.iter().map_while(|item| if let LogItem::Entry(entry) = item { Some(entry) } else { None }).take_while(|entry| entry.at == started.at);
    let together = together.map(|entry| (entry.message.as_str(), entry.service.as_ref())).collect::<Vec<_>>();
    assert!(together.contains(&("started", None)), "it begins with the entries of that time, as the journal gives those it receives together the same: {together:?}");
    Ok(())
}

#[tokio::test]
async fn a_service_is_frozen_restarted_and_stopped_by_its_name() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let web = scripted("web", "sleep 600 & wait");
    apply(&services, slice::from_ref(&web)).await?;
    let running = process(&services, &web.id).await?;
    let shown = |property: &str| container.exec(&["systemctl", "show", "--value", "--property", property, "example.web.service"]);
    services.control(&web.id, Control::Freeze).await?;
    let group = container.exec(&["cat", &format!("/sys/fs/cgroup{}/cgroup.procs", shown("ControlGroup")?)])?;
    let halted = group.lines().map(str::parse).collect::<Result<BTreeSet<u32>, _>>()?;
    assert_eq!((shown("FreezerState")?.as_str(), services.processes(&web.id).await?), ("frozen", halted));
    services.control(&web.id, Control::Thaw).await?;
    assert_eq!((shown("FreezerState")?.as_str(), process(&services, &web.id).await?), ("running", running));

    services.control(&web.id, Control::Restart).await?;
    assert_ne!(process(&services, &web.id).await?, running);
    services.control(&web.id, Control::Stop).await?;
    assert_matches!(process(&services, &web.id).await?, ProcessState::NotLoaded | ProcessState::Ended(_));
    for action in [Control::Stop, Control::Disable] {
        assert_matches!(services.control(&system("wbe"), action).await, Err(ServiceError::NotLoaded { .. }), "{action:?} of a misspelled name");
    }
    services.control(&web.id, Control::Start).await?;
    assert_matches!(process(&services, &web.id).await?, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_service_left_out_of_a_run_keeps_its_interrupted_change_and_a_user_unit_returns_with_the_next_login() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let declared = [Service { trigger: unready(Duration::from_mins(5)), ..sleeper("web", Scope::User, "700") }, sleeper("api", Scope::User, "600")];
    let [waiting, other] = &declared;
    let pending = until_started(&services, &waiting.id, services.reconcile(PREFIX, slice::from_ref(waiting), |_| true, PARALLEL)).await?;
    services.reconcile(PREFIX, &declared, |id| *id == other.id, PARALLEL).await.map_err(first)?;
    assert_matches!(process(&services, &other.id).await?, ProcessState::Running { .. });
    assert_eq!(process(&services, &waiting.id).await?, pending, "the interrupted service keeps its process");
    assert_eq!(services.plan(PREFIX, &declared).await.map_err(first)?.interrupted().collect::<Vec<_>>(), [&waiting.id]);

    let web = sleeper("web", Scope::User, "600");
    apply(&services, slice::from_ref(&web)).await?;
    container.exec(&["systemctl", "stop", "user@1000.service"])?;
    let next = manager(container.connect().await?.into()).await?;
    assert_matches!(process(&next, &web.id).await?, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_home_its_manager_does_not_read_gets_its_services_installed_and_reaches_none_of_another_home() -> Result<(), Box<dyn Error>> {
    let (_container, own) = start().await?;
    let web = sleeper("web", Scope::User, "600");
    apply(&own, slice::from_ref(&web)).await?;
    let running = process(&own, &web.id).await?;
    assert_matches!(running, ProcessState::Running { .. });

    let home = own.home.join("other");
    let (other, export) = (ServiceManager { user: folders(home.clone()), home, ..own.clone() }, sleeper("export", Scope::User, "600"));
    apply(&other, slice::from_ref(&export)).await?;
    assert_eq!((changed(&other, PREFIX, slice::from_ref(&export)).await?, process(&own, &web.id).await?), (Vec::new(), running));
    assert_matches!(other.control(&export.id, Control::Restart).await, Err(ServiceError::Offline { .. }));
    Ok(())
}

#[tokio::test]
async fn a_change_that_loses_its_connection_is_reverted_through_a_new_one() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let web = sleeper("web", Scope::System, "600");
    apply(&services, slice::from_ref(&web)).await?;
    let waiting = Service { trigger: unready(Duration::from_mins(5)), ..sleeper("web", Scope::System, "700") };
    let mut changing = pin!(services.reconcile(PREFIX, slice::from_ref(&waiting), |_| true, PARALLEL));
    until_started(&services, &waiting.id, changing.as_mut()).await?;
    container.exec(&["pkill", "--oldest", "--full", "^sshd-session: trial"])?;
    let failed = timeout(DEADLINE, changing).await?;
    assert!(failed.is_err() && services.machine.is_disconnected(), "{failed:?}");
    let next = manager(container.connect().await?.into()).await?;
    let plan = next.plan(PREFIX, slice::from_ref(&web)).await.map_err(first)?;
    assert_eq!((plan.interrupted().count(), plan.changes().count()), (0, 0), "{plan:?}");
    Ok(())
}

#[tokio::test]
async fn a_run_missed_while_the_machine_was_off_starts_with_its_timer_and_ends_after_its_time() -> Result<(), Box<dyn Error>> {
    const MISSED: &str = r#"systemctl stop "$1" && touch -d '8 days ago' "/var/lib/systemd/timers/stamp-$1" && systemctl start "$1""#;
    let (container, services) = start().await?;
    let weekly = Timing::Interval(const { Period::from_mins(7 * 24 * 60).unwrap() });
    let export = Service {
        trigger: Trigger::Schedule { schedule: Schedule { timing: weekly, within: Duration::from_secs(2) }, .. },
        stop: Stop { signal: None, within: Duration::from_secs(1) },
        ..exporting("trap : TERM; while :; do sleep 0.1; done")
    };
    apply(&services, slice::from_ref(&export)).await?;
    assert_eq!(process(&services, &export.id).await?, ProcessState::NotLoaded, "nothing was missed yet");
    container.exec(&["sh", "-c", MISSED, "sh", "example.export.timer"])?;
    until(async || Ok(process(&services, &export.id).await?.pid().is_some())).await?;
    assert_eq!(timeout(DEADLINE, services.wait_until_ended(&export.id)).await??.process, ProcessState::Ended(ExitStatus::Signalled(9)));
    Ok(())
}

#[tokio::test]
async fn a_run_has_ended_once_its_unit_is_done_with_what_belongs_to_it() -> Result<(), Box<dyn Error>> {
    const SLOW: &str = "[Service]\nExecStartPre=/bin/sh -c 'sleep 2; echo before >> /tmp/steps'\nExecStop=/bin/sh -c 'sleep 2; echo after >> /tmp/steps'\n";
    const BEGIN: &str = r#"mkdir "$1.d" && printf %s "$2" > "$1.d/slow.conf" && systemctl daemon-reload && systemctl start --no-block "${1##*/}""#;
    let (container, services) = start().await?;
    let export = exporting("echo run >> /tmp/steps");
    apply(&services, slice::from_ref(&export)).await?;
    container.exec(&["sh", "-c", BEGIN, "sh", "/etc/systemd/system/example.export.service", SLOW])?;
    timeout(DEADLINE, services.wait_until_ended(&export.id)).await??;
    assert_eq!(container.exec(&["cat", "/tmp/steps"])?, "before\nrun\nafter");
    Ok(())
}

#[rstest]
#[case::ended_by_the_signal("touch /tmp/armed; exec sleep 600", ExitStatus::Signalled(15))]
#[case::ended_by_itself_at_the_signal("trap 'exit 7' TERM; touch /tmp/armed; while :; do sleep 0.1; done", ExitStatus::Exited(7))]
#[tokio::test]
async fn a_stopped_run_tells_its_end_which_systemd_forgets(#[case] script: &str, #[case] want: ExitStatus) -> Result<(), Box<dyn Error>> {
    const BEGIN: &str = "systemctl start --no-block example.export.service && until test -e /tmp/armed; do sleep 0.1; done";
    let (container, services) = start().await?;
    let export = exporting(script);
    apply(&services, slice::from_ref(&export)).await?;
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
    let (container, services) = start().await?;
    let relay = |word: &str| Service {
        files: [("/etc/shop/word".into(), File { bytes: word.into(), on_change: OnChange::Reload, .. })].into(),
        trigger: Trigger::Continuous {
            restart: Restart::OnFailure,
            readiness: Some(Readiness::Notify { within: Duration::from_secs(10) }),
            watchdog: Some(Duration::from_secs(3)),
            reload: ServiceReload::Notify,
            ..
        },
        ..scripted("relay", PROGRAM)
    };
    let id = system("relay");
    let applied = async |word: &str| {
        apply(&services, &[relay(word)]).await?;
        Ok::<_, Box<dyn Error>>((container.exec(&["cat", "/tmp/taken"])?, process(&services, &id).await?))
    };
    let (started, running) = applied("first").await?;
    assert_eq!((started.as_str(), applied("second").await?), ("first", ("second".to_owned(), running)), "each run waits until the program took its file, and a reload keeps the process");
    container.exec(&["touch", "/tmp/silent"])?;
    until(async || Ok(matches!(process(&services, &id).await?, next @ ProcessState::Running { .. } if next != running))).await
}

#[tokio::test]
async fn a_schedule_and_a_service_take_over_a_name_from_each_other() -> Result<(), Box<dyn Error>> {
    let (_container, services) = start().await?;
    let daemon = sleeper("export", Scope::System, "600");
    let timer = exporting(":");
    let status = async || services.status(&daemon.id).await.map(Option::unwrap_or_default);
    for (declared, next) in [(&timer, &daemon), (&daemon, &timer), (&timer, &daemon)] {
        apply(&services, slice::from_ref(declared)).await?;
        let observed = status().await?;
        assert_eq!(
            (observed.is_active(), observed.next.is_some(), matches!(observed.process, ProcessState::Running { .. })),
            (true, declared.trigger.schedule().is_some(), declared.trigger.schedule().is_none()),
            "{observed:?}"
        );
        let plan = services.plan(PREFIX, slice::from_ref(next)).await.map_err(first)?;
        assert_eq!(plan.changes().find_map(|change| change.comparison.as_ref()).map(|comparison| comparison.enabled), Some(observed.enabled), "the installed unit still starts at boot");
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
    let (container, services) = start().await?;
    container.exec(&["touch", ANCHOR])?;
    let environment = [("REGION".to_owned(), "west".to_owned())].into();
    let export = Service { environment, while_exists: Some(ANCHOR.into()), ..exporting("touch /tmp/exported") };
    apply(&services, slice::from_ref(&export)).await?;
    services.control(&export.id, Control::Start).await?;
    container.exec(&["rm", "/tmp/exported", ANCHOR])?;
    assert_eq!(changed(&services, PREFIX, slice::from_ref(&export)).await?, [], "it stays until it starts again");

    drop(services.control(&export.id, Control::Start).await);
    until(async || {
        let left = services.observe(PREFIX, &[]).await.map_err(first)?;
        Ok(left.services.is_empty() && left.files.keys().all(|path| path.extension().is_some_and(|kind| kind == "lock")))
    })
    .await?;
    assert!(container.exec(&["test", "-e", "/tmp/exported"]).is_err(), "the program does not run without its path");
    Ok(())
}
