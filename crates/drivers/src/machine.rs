use core::iter;
use std::ffi::OsStr;

use futures::future;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_planner::docker::access::{GROUP, RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::machine::{Docker, Held, Login, Step};

use crate::DriverError;
use crate::fetch::{client, fetched};
use crate::ssh::{self, Machine};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn held(machine: &Machine) -> Result<Held, NEVec<DriverError>> {
    let (id, cli, systemd, command) = future::join4(
        ssh::succeeded(machine, b"id -u && id -nG", b""),
        ssh::ran(machine, b"docker version --format '{{.Client.Version}}'", b""),
        ssh::ran(machine, b"systemctl is-active --quiet docker.service docker.socket", b""),
        ssh::ran(machine, b"command -v git", b""),
    )
    .await;
    let read = Validated::from(id).map4(Validated::from(cli), Validated::from(systemd), Validated::from(command), |user, version, active, found| {
        let mut lines = user.split(|byte| *byte == b'\n');
        let login = match (lines.next(), lines.next()) {
            (Some(b"0"), _) => Login::Root,
            (_, Some(groups)) if groups.split(u8::is_ascii_whitespace).any(|group| group == GROUP.as_bytes()) => Login::Grouped,
            (_, _) => Login::Ungrouped,
        };
        let release = String::from_utf8_lossy(version.out.trim_ascii()).into_owned();
        let docker = (!release.is_empty()).then_some(Docker { release, running: active.status == 0 });
        Held { docker, login, git: found.status == 0 }
    });
    read.ok()
}

pub async fn converged(machine: Machine, steps: &[Step]) -> Result<Machine, DriverError> {
    const GIT: &str = "if command -v apt-get > /dev/null; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq git; else dnf install -y -q git; fi";
    let release = RELEASE.to_string();
    let mut reached = machine;
    for step in steps {
        let (words, script): (&[&str], _) = match step {
            Step::Docker => (&["sh", "-s", "--", "--version", release.as_str()], fetched(&client()?, SCRIPT, SCRIPT_SHA256).await?),
            Step::Start => (&["systemctl", "enable", "--now", "docker.service"], Vec::new()),
            Step::Group => (&["usermod", "-aG", GROUP, &*reached.user], Vec::new()),
            Step::Git => (&["sh", "-c", GIT], Vec::new()),
        };
        let line = ssh::spoken(iter::chain(ssh::RAISED, words.iter().copied()).map(OsStr::new));
        ssh::succeeded(&reached, line.as_encoded_bytes(), &script).await?;
        reached = match step {
            Step::Group => ssh::again(&reached).await?,
            Step::Docker | Step::Start | Step::Git => reached,
        };
    }
    Ok(reached)
}
