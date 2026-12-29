use core::{assert_matches, error::Error, num::NonZero};
use std::path::Path;

use uuid::Uuid;
use zirbana_machine::commands::Privilege;
use zirbana_machine::maintenance::{Attempt, Boot, Failure, PackageCommand, Resolution, Update};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn successful_updates_survive_unit_collection_without_suppressing_the_next_attempt() -> Result<(), Box<dyn Error>> {
    let (host, client) = Container::start().await?;
    let machine = Machine::from(client);
    let apt = br#"#!/bin/sh
case " $* " in
    *' upgrade '*)
        printf . >>/srv/upgrades
        test ! -p /srv/started || { printf . >/srv/started; timeout 30 cat /srv/continue; };;
esac
"#;
    machine.write(Path::new("/usr/bin/apt-get"), apt, 0o755, Privilege::Root).await?;
    let boot = machine.boot().await?;
    let [first, next, unstarted] = [1, 2, 3].map(|id| Attempt { host: boot.host, id: Uuid::from_u128(id) });
    let foreign = Attempt { host: Uuid::nil(), ..first };
    assert_matches!(machine.start_updates(foreign).await, Err(MachineError::Command { .. }));
    assert_matches!(machine.reboot(Boot { host: foreign.host, id: Uuid::nil() }).await, Err(MachineError::Command { .. }));
    let collect = async |target: &Machine, attempt: Attempt| {
        let unit = attempt.unit();
        target.exec(["systemctl", "start", &unit], &[], Privilege::Root).await?;
        target.exec(["systemctl", "stop", &unit], &[], Privilege::Root).await.map(drop)
    };
    machine.start_updates(first).await?;
    collect(&machine, first).await?;
    let resumed = Machine::from(host.connect().await?);
    assert_eq!((resumed.update_progress(first).await?, resumed.update_progress(next).await?), (Update::Finished, Update::Absent));
    assert_matches!(resumed.update_progress(foreign).await, Err(MachineError::Command { .. }));
    resumed.start_updates(first).await?;
    collect(&resumed, first).await?;
    resumed.exec(["mkfifo", "/srv/started", "/srv/continue"], &[], Privilege::Root).await?;
    resumed.start_updates(next).await?;
    resumed.exec(["timeout", "30", "cat", "/srv/started"], &[], Privilege::Root).await?;
    let during = (resumed.update_progress(first).await?, resumed.update_progress(next).await?, resumed.update_progress(unstarted).await?);
    assert_matches!(resumed.end_updates(next).await, Err(MachineError::Command { .. }));
    resumed.exec(["timeout", "30", "sh", "-c", "printf . >/srv/continue"], &[], Privilege::Root).await?;
    collect(&resumed, next).await?;
    resumed.end_updates(first).await?;
    assert_eq!(during, (Update::Finished, Update::Running, Update::Absent));
    resumed.exec(["rm", "/usr/bin/apt-get"], &[], Privilege::Root).await?;
    let upgrades = resumed.exec(["cat", "/srv/upgrades"], &[], Privilege::Root).await?;
    assert_eq!((resumed.update_progress(first).await?, resumed.update_progress(next).await?, upgrades.len()), (Update::Finished, Update::Finished, 2));
    Ok(())
}

#[tokio::test]
async fn an_unreported_exit_stays_unresolved_after_collecting_the_failed_unit() -> Result<(), Box<dyn Error>> {
    let (_host, client) = Container::start().await?;
    let machine = Machine::from(client);
    let docker = b"[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/true\n";
    machine.write(Path::new("/etc/systemd/system/docker.service"), docker, 0o644, Privilege::Root).await?;
    machine.exec(["systemctl", "start", "docker.service"], &[], Privilege::Root).await?;
    let code = NonZero::try_from(23_u8)?;
    let apt = format!(
        r#"#!/bin/sh
case " $* " in
    *' update '*) printf . >>/srv/refreshes; systemctl stop docker.service; kill -KILL "$PPID";;
    *' upgrade '*) printf . >>/srv/upgrades; test -s /srv/repairs || {{ touch /var/lib/dpkg/updates/0000; exit {code}; }};;
    *' install '*) printf . >>/srv/docker; test -e /srv/configured || {{ touch /srv/half-configured; exit {code}; }};;
esac
"#
    );
    machine.write(Path::new("/usr/bin/apt-get"), apt.as_bytes(), 0o755, Privilege::Root).await?;
    let attempt = Attempt { host: machine.boot().await?.host, id: Uuid::from_u128(1) };
    let fail = async || {
        machine.start_updates(attempt).await?;
        let unit = attempt.unit();
        assert_matches!(machine.exec(["systemctl", "start", &unit], &[], Privilege::Root).await, Err(MachineError::Command { .. }));
        machine.exec(["systemctl", "reset-failed", &unit], &[], Privilege::Root).await.map(drop)
    };
    let lose_runner = async || {
        fail().await?;
        machine.reset_updates(attempt).await?;
        machine.exec(["systemctl", "is-active", "--quiet", "docker.service"], &[], Privilege::Root).await?;
        let Update::Uncertain(command) = machine.update_progress(attempt).await? else { return Err("lost the unresolved command".into()) };
        Ok::<_, Box<dyn Error>>(command)
    };
    let first = lose_runner().await?;
    machine.resolve_update(&first, Resolution::Retry).await?;
    let second = lose_runner().await?;
    assert_eq!((first.command, second.command), (PackageCommand::Refresh, PackageCommand::Refresh));
    assert_matches!(machine.resolve_update(&first, Resolution::Completed).await, Err(MachineError::Command { .. }));
    assert_eq!(machine.update_progress(attempt).await?, Update::Uncertain(second));
    machine.resolve_update(&second, Resolution::Completed).await?;
    fail().await?;
    let failed = Failure::Package { command: PackageCommand::Security, code };
    assert_eq!(machine.update_progress(attempt).await?, Update::Failed(failed));
    machine.reset_updates(attempt).await?;
    let repair = br#"#!/bin/sh
set -eu
pending=/var/lib/dpkg/updates/0000
test ! -e "$pending" || { rm "$pending"; kill -KILL "$PPID"; exit 0; }
test ! -e /srv/half-configured || { mv /srv/half-configured /srv/configured; exit 0; }
printf . >>/srv/repairs
"#;
    machine.write(Path::new("/usr/bin/dpkg"), repair, 0o755, Privilege::Root).await?;
    let interrupted = lose_runner().await?;
    assert_eq!(interrupted.command, PackageCommand::RepairSecurity);
    machine.resolve_update(&interrupted, Resolution::Retry).await?;
    let query = br#"#!/bin/sh
status=installed
test ! -e /srv/half-configured || status=half-configured
printf '%s docker-ce\n' "$status"
"#;
    machine.write(Path::new("/usr/bin/dpkg-query"), query, 0o755, Privilege::Root).await?;
    fail().await?;
    assert_eq!(machine.update_progress(attempt).await?, Update::Failed(Failure::Package { command: PackageCommand::Docker, code }));
    machine.reset_updates(attempt).await?;
    machine.start_updates(attempt).await?;
    machine.exec(["systemctl", "start", &attempt.unit()], &[], Privilege::Root).await?;
    let commands = ["/srv/refreshes", "/srv/repairs", "/srv/upgrades", "/srv/docker"].map(Path::new);
    let runs = machine.read_all(commands, Privilege::Root).await?;
    assert_eq!((machine.update_progress(attempt).await?, commands.map(|path| runs.get(path).map(Vec::len))), (Update::Finished, [Some(2), Some(1), Some(2), Some(2)]));
    Ok(())
}
