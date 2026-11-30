use core::iter;

use futures::future;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use validated::Validated;
use zirbana_planner::docker::access::{GROUP, RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::machine::{Read, Step};
use zirbana_ssh::Connection;
use zirbana_store::client;

use crate::DriverError;
use crate::fetch::fetched;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(machine: &Connection) -> Result<Read, NEVec<DriverError>> {
    let (id, cli, systemd, command) = future::join4(
        zirbana_ssh::succeeded(machine, ["sh", "-c", "id -u && id -nG"], b""),
        zirbana_ssh::ran(machine, ["docker", "version", "--format", "{{.Client.Version}}"], b""),
        zirbana_ssh::ran(machine, ["systemctl", "is-active", "--quiet", "docker.service", "docker.socket"], b""),
        zirbana_ssh::ran(machine, ["sh", "-c", "command -v git"], b""),
    )
    .await;
    let held = Validated::from(id).map4(Validated::from(cli), Validated::from(systemd), Validated::from(command), |login, docker, running, git| Read {
        login,
        release: docker.stdout,
        running: running.status,
        git: git.status,
    });
    held.ok().map_err(|failures| failures.into_nonempty_iter().map(DriverError::from).collect())
}

pub async fn converged(machine: Connection, steps: &[Step]) -> Result<Connection, DriverError> {
    const GIT: &str = "if command -v apt-get > /dev/null; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq git; else dnf install -y -q git; fi";
    let release = RELEASE.to_string();
    let mut reached = machine;
    for step in steps {
        let (words, script): (&[&str], _) = match step {
            Step::Docker => (&["sh", "-s", "--", "--version", release.as_str()], fetched(&client()?, SCRIPT, SCRIPT_SHA256).await?),
            Step::Start => (&["systemctl", "enable", "--now", "docker.service"], Vec::new()),
            Step::Group => (&["usermod", "-aG", GROUP, reached.user()], Vec::new()),
            Step::Git => (&["sh", "-c", GIT], Vec::new()),
        };
        zirbana_ssh::succeeded(&reached, iter::chain(zirbana_ssh::RAISED, words.iter().copied()), &script).await?;
        reached = match step {
            Step::Group => zirbana_ssh::again(&reached).await?,
            Step::Docker | Step::Start | Step::Git => reached,
        };
    }
    Ok(reached)
}
