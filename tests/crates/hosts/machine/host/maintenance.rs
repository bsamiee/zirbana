use core::{assert_matches, error::Error, num::NonZero, time::Duration};
use std::path::Path;

use futures::future::join;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Content;
use zirbana_machine::maintenance::{Attempt, Boot, Failure, PackageCommand, Resolution, Update};
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh_tests::Container;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn program(machine: &Machine, path: &str, script: &str) -> Result<(), MachineError> { machine.place([(Path::new(path), Content::file(script, 0o755))], Privilege::Root).await.map(drop) }

async fn outcome(machine: &Machine, attempt: Attempt) -> Result<Update, MachineError> {
    loop {
        match attempt.progress(machine).await? {
            Update::Running => sleep(Duration::from_millis(100)).await,
            update => break Ok(update),
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_finished_attempt_stays_finished_on_a_new_connection_and_leaves_the_next_one_to_start() -> Result<(), Box<dyn Error>> {
    const APT: &str = r#"#!/bin/sh
        case " $* " in *' upgrade '*)
            printf . >>/srv/upgrades
            test ! -p /srv/started || { printf . >/srv/started; timeout 30 cat /srv/continue; };;
        esac"#;
    const RUN_OF_SYSTEMD_252: &str = r#"#!/bin/sh
        case " $* " in *' --expand-environment'*) echo 'unrecognized option' >&2; exit 1;; esac
        exec /usr/bin/systemd-run "$@""#;
    let (host, client) = Container::start().await?;
    let machine = Machine::from(client);
    program(&machine, "/usr/bin/apt-get", APT).await?;
    program(&machine, "/usr/local/bin/systemd-run", RUN_OF_SYSTEMD_252).await?;
    let boot = machine.boot().await?;
    let [first, next, unstarted] = [1, 2, 3].map(|id| Attempt { host: boot.host, id: Uuid::from_u128(id) });
    let foreign = Attempt { host: Uuid::nil(), ..first };
    assert_matches!(foreign.start(&machine).await, Err(MachineError::Failed { .. }));
    assert_matches!(machine.reboot(Boot { host: foreign.host, id: Uuid::nil() }).await, Err(MachineError::Command { .. }));
    let resumed = Machine::from(host.connect().await?);
    assert_matches!(Box::pin(join(first.start(&machine), first.start(&resumed))).await, (Ok(()), Ok(())), "the second caller finds the unit of the first");
    assert_eq!(outcome(&machine, first).await?, Update::Finished);
    first.start(&resumed).await?;
    assert_eq!((outcome(&resumed, first).await?, next.progress(&resumed).await?), (Update::Finished, Update::Absent));
    resumed.exec(["mkfifo", "/srv/started", "/srv/continue"], &[], Privilege::Root).await?;
    next.start(&resumed).await?;
    resumed.exec(["timeout", "30", "cat", "/srv/started"], &[], Privilege::Root).await?;
    let during = (first.progress(&resumed).await?, next.progress(&resumed).await?, unstarted.progress(&resumed).await?);
    assert_matches!(next.reset(&resumed).await, Err(MachineError::Failed { .. }), "a running command keeps its services");
    resumed.exec(["timeout", "30", "sh", "-c", "printf . >/srv/continue"], &[], Privilege::Root).await?;
    assert_eq!((during, outcome(&resumed, next).await?), ((Update::Finished, Update::Running, Update::Absent), Update::Finished));
    let upgrades = resumed.exec(["cat", "/srv/upgrades"], &[], Privilege::Root).await?;
    assert_eq!(upgrades.len(), 2, "each attempt upgrades once");
    resumed.exec(shell("sed -i /^VERSION_CODENAME=/d /usr/lib/os-release", [""; 0]), &[], Privilege::Root).await?;
    assert_matches!(unstarted.start(&resumed).await, Err(MachineError::Malformed { .. }), "without a codename no archive of security updates can be selected");
    program(&resumed, "/usr/local/bin/systemctl", "#!/bin/sh\n").await?;
    assert_matches!(unstarted.progress(&resumed).await, Err(MachineError::Malformed { .. }), "an unknown state is no running unit");
    Ok(())
}

#[tokio::test]
async fn a_lost_exit_waits_for_a_decision_and_a_retried_upgrade_first_configures_what_is_pending() -> Result<(), Box<dyn Error>> {
    const APT: &str = r#"#!/bin/sh
        case " $* " in
            *' update '*) printf . >>/srv/refreshes; systemctl stop docker.service; kill -KILL "$PPID";;
            *' upgrade '*) printf . >>/srv/upgrades; test -e /srv/configured || { touch /srv/pending; exit 23; };;
            *' install '*) printf . >>/srv/docker;;
        esac"#;
    const DPKG: &str = "#!/bin/sh\ntest ! -e /srv/pending || mv /srv/pending /srv/configured\n";
    let (_host, client) = Container::start().await?;
    let machine = Machine::from(client);
    let docker = b"[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/true\n";
    machine.place([(Path::new("/etc/systemd/system/docker.service"), Content::file(docker, 0o644))], Privilege::Root).await?;
    machine.exec(["systemctl", "start", "docker.service"], &[], Privilege::Root).await?;
    program(&machine, "/usr/bin/apt-get", APT).await?;
    program(&machine, "/usr/bin/dpkg", DPKG).await?;
    program(&machine, "/usr/bin/dpkg-query", "#!/bin/sh\nprintf 'half-configured\\tdocker-ce\\n'\n").await?;
    let attempt = Attempt { host: machine.boot().await?.host, id: Uuid::from_u128(1) };
    let lose_worker = async || {
        attempt.start(&machine).await?;
        outcome(&machine, attempt).await?;
        attempt.reset(&machine).await?;
        machine.exec(["systemctl", "is-active", "--quiet", "docker.service"], &[], Privilege::Root).await?;
        let Update::Uncertain(outstanding) = attempt.progress(&machine).await? else { return Err("lost the undecided command".into()) };
        Ok::<_, Box<dyn Error>>(outstanding)
    };
    let first = lose_worker().await?;
    first.resolve(&machine, Resolution::Retry).await?;
    let second = lose_worker().await?;
    assert_eq!((first.command, second.command), (PackageCommand::Refresh, PackageCommand::Refresh));
    assert_matches!(first.resolve(&machine, Resolution::Completed).await, Err(MachineError::Failed { .. }));
    assert_eq!(attempt.progress(&machine).await?, Update::Uncertain(second));
    second.resolve(&machine, Resolution::Completed).await?;
    attempt.start(&machine).await?;
    let failed = Failure::Package { command: PackageCommand::Security, code: NonZero::try_from(23_u8)? };
    assert_eq!(outcome(&machine, attempt).await?, Update::Failed(failed.clone()));
    attempt.reset(&machine).await?;
    assert_eq!(attempt.progress(&machine).await?, Update::Failed(failed), "the failure can still be reported after the services are back");
    attempt.start(&machine).await?;
    assert_eq!(outcome(&machine, attempt).await?, Update::Finished);
    let commands = ["/srv/refreshes", "/srv/upgrades", "/srv/docker"].map(Path::new);
    let runs = machine.read_all(commands, Privilege::Root).await?;
    assert_eq!(commands.map(|path| runs.get(path).map(Vec::len)), [Some(2), Some(2), Some(1)], "a recorded success never runs again");
    Ok(())
}
