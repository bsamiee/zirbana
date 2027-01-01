use core::error::Error;
use core::time::Duration;
use core::{assert_matches, pin::pin, slice};
use std::collections::BTreeSet;
use std::path::PathBuf;

use futures::{StreamExt, TryStreamExt};
use nonempty_collections::nev;
use tokio::time::timeout;
use zirbana_service_manager::supervision::{OnChange, Restart, Scope, ServiceReload, Signal};
use zirbana_service_manager::units::Units;
use zirbana_service_manager::{Control, File, LogEntry, LogItem, LogQuery, LogSource, LogStart, ProcessState, Readiness, Service, ServiceError, ServiceManager, Severity, Trigger};

use super::fixtures::{DEADLINE, Host, NOTHING, exporting, goes_on, pending, scripted, settles, sleeper, system};
use crate::fixtures::{PREFIX, first};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTROL]

#[tokio::test]
async fn a_service_and_a_schedule_are_controlled_by_name() -> Result<(), Box<dyn Error>> {
    let host = Host::start().await?;
    let (web, export) = (scripted("web", "sleep 600 & wait"), exporting(":"));
    host.apply(&[web.clone(), export.clone()]).await?;
    let running = host.running().await?;
    let shown = |property: &str| host.container.exec(&["systemctl", "show", "--value", "--property", property, "example.web.service"]);
    host.services.control(&web.id, Control::Freeze).await?;
    let group = host.container.exec(&["cat", &format!("/sys/fs/cgroup{}/cgroup.procs", shown("ControlGroup")?)])?;
    let halted = group.lines().map(str::parse).collect::<Result<BTreeSet<u32>, _>>()?;
    assert_eq!((shown("FreezerState")?.as_str(), host.services.processes(&web.id).await?), ("frozen", halted));
    host.services.control(&web.id, Control::Thaw).await?;
    assert_eq!((shown("FreezerState")?.as_str(), host.since(&running).await?), ("running", vec![goes_on("export"), goes_on("web")]));

    host.services.control(&web.id, Control::Restart).await?;
    let restarted = host.process(&web.id).await?;
    assert!(restarted.pid().is_some_and(|pid| running.get(&web.id).is_some_and(|(former, _)| *former != Some(pid))), "{restarted:?} after {running:?}");
    host.services.control(&web.id, Control::Stop).await?;
    assert_matches!(host.process(&web.id).await?, ProcessState::NotLoaded | ProcessState::Ended(_));
    host.services.control(&web.id, Control::Start).await?;
    assert_matches!(host.process(&web.id).await?, ProcessState::Running { .. });

    for (action, enabled, is_active) in [(Control::Disable, false, true), (Control::Enable, true, true), (Control::Stop, true, false)] {
        host.services.control(&export.id, action).await?;
        let observed = host.services.status(&export.id).await?.unwrap_or_default();
        assert_eq!((observed.enabled, observed.is_active()), (Some(enabled), is_active), "{action:?} reaches the schedule");
        assert_matches!(host.services.control(&system("wbe"), action).await, Err(ServiceError::NotLoaded { .. }), "{action:?} of a misspelled name");
    }
    Ok(())
}

#[tokio::test]
async fn a_service_whose_unit_somebody_else_changed_is_not_restarted() -> Result<(), Box<dyn Error>> {
    const DROP_IN: &str = "/etc/systemd/system/example.web.service.d/own.conf";
    let host = Host::start().await?;
    let web = sleeper("web", Scope::System, "600");
    host.apply(slice::from_ref(&web)).await?;
    let running = host.process(&web.id).await?;
    host.sh("echo '# own' >>/etc/systemd/system/example.web.service")?;
    assert_matches!(host.services.control(&web.id, Control::Restart).await, Err(ServiceError::Outdated { service }) if service == web.id, "systemd would start the version it read before");
    host.sh(&format!("install -D /dev/null {DROP_IN}; printf '[Service]\nNice=5\n' >{DROP_IN}; systemctl daemon-reload"))?;
    assert_matches!(host.services.control(&web.id, Control::Restart).await, Err(ServiceError::Overridden { paths, .. }) if paths == nev![PathBuf::from(DROP_IN)]);
    assert_eq!(host.process(&web.id).await?, running);
    Ok(())
}

#[tokio::test]
async fn a_program_that_notifies_is_awaited_reloaded_and_restarted_after_a_silence() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &str = "
        trap 'systemd-notify --reloading; sleep 1; cat /etc/shop/word > /tmp/taken; systemd-notify --ready' HUP
        sleep 1; cat /etc/shop/word > /tmp/taken; systemd-notify --ready
        until test -e /tmp/silent; do systemd-notify WATCHDOG=1; sleep 0.2; done
        rm /tmp/silent; exec sleep 600";
    let host = Host::start().await?;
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
    let applied = async |word: &str| {
        host.apply(&[relay(word)]).await?;
        Ok::<_, Box<dyn Error>>((host.sh("cat /tmp/taken")?, host.process(&system("relay")).await?))
    };
    let (started, running) = applied("first").await?;
    assert_eq!((started.as_str(), applied("second").await?), ("first", ("second".to_owned(), running)), "each run waits until the program took its file, and a reload keeps the process");
    host.sh("touch /tmp/silent")?;
    settles(&true, async || Ok(host.process(&system("relay")).await?.pid().is_some_and(|pid| running.pid() != Some(pid)))).await
}

#[tokio::test]
async fn a_folder_its_manager_does_not_read_keeps_its_files_and_starts_nothing() -> Result<(), Box<dyn Error>> {
    const OWN_PATHS: &str = r"
        mkdir /etc/systemd/system/user@1000.service.d
        printf '[Service]\nEnvironment=SYSTEMD_UNIT_PATH=/usr/lib/systemd/user:/home/trial/.config/systemd/user\n' > /etc/systemd/system/user@1000.service.d/paths.conf
        systemctl daemon-reload
        systemctl restart user@1000.service";
    let host = Host::start().await?;
    let [web, export] = ["web", "export"].map(|name| sleeper(name, Scope::User, "600"));
    host.apply(slice::from_ref(&web)).await?;
    let running = host.process(&web.id).await?;
    assert_matches!(running, ProcessState::Running { .. });
    let home = host.services.home.join("other");
    let other = ServiceManager { user: home.clone().into(), home, ..host.services.clone() };
    other.group(PREFIX).reconcile(slice::from_ref(&export)).await.map_err(first)?;
    assert_eq!(pending(other.group(PREFIX), slice::from_ref(&export)).await?, NOTHING);
    assert_eq!(host.process(&web.id).await?, running, "a service of another home stays");
    assert_matches!(other.control(&export.id, Control::Restart).await, Err(ServiceError::Offline { .. }));

    host.sh(OWN_PATHS)?;
    let units = Units::connect(&host.services.machine, Scope::User).await?;
    assert_matches!(units.runtime(), Err(ServiceError::Offline { scope: Scope::User, .. }), "it reads no folder that the next boot empties");
    Ok(())
}

// --- [JOURNAL]

#[tokio::test]
async fn a_service_is_read_by_its_name_in_the_journal() -> Result<(), Box<dyn Error>> {
    let host = Host::start().await?;
    let web = scripted("web", "trap 'echo hangup' HUP; printf '%05000d\\n' 0; echo '<4>started'; while :; do sleep 0.1; done");
    let agent = Service { id: sleeper("agent", Scope::User, "").id, ..web.clone() };
    host.apply(&[web.clone(), agent.clone()]).await?;
    let source = LogSource::Services { ids: nev![web.id.clone(), agent.id.clone()], login: Some("trial".to_owned()) };
    let written = host.services.logs(&LogQuery { source, fields: ["_COMM".to_owned()].into(), start: LogStart::Last(20), follow: true }).await?;
    let printed = written.try_filter_map(async |item| {
        Ok(match item {
            LogItem::Entry(entry) if entry.fields.get("_COMM").is_some_and(|command| command == "sh") => Some(entry),
            LogItem::Entry(_) | LogItem::Gap | LogItem::Unreadable { .. } => None,
        })
    });
    let mut printed = pin!(printed);
    let earlier = timeout(DEADLINE, printed.by_ref().take(4).try_collect::<Vec<_>>()).await??;
    let told = earlier.iter().map(|LogEntry { service, severity, message, .. }| (service.clone(), *severity, message.clone())).collect::<BTreeSet<_>>();
    let lines = [(Severity::Info, "0".repeat(5000)), (Severity::Warning, "started".to_owned())];
    assert_eq!(told, [&web, &agent].into_iter().flat_map(|service| lines.clone().map(|(severity, line)| (Some(service.id.clone()), Some(severity), line))).collect());
    host.services.control(&web.id, Control::Signal(Signal::Hup)).await?;
    let hangup = timeout(DEADLINE, printed.next()).await?.ok_or("the journal ended")??;
    assert_matches!(&hangup, LogEntry { message, service, at: Some(_), pid: Some(_), .. } if message == "hangup" && service.as_ref() == Some(&web.id));

    let since = LogStart::Since(hangup.at.ok_or("an entry has its time")?);
    let source = LogSource::Matches(nev![("_SYSTEMD_UNIT".to_owned(), "example.web.service".to_owned())]);
    let written = host.services.logs(&LogQuery { source, start: since, .. }).await?.try_collect::<Vec<_>>().await?;
    assert_matches!(written.as_slice(), [LogItem::Entry(LogEntry { message, service: None, .. })] if message == "hangup", "it begins with the entries of that time");
    Ok(())
}
