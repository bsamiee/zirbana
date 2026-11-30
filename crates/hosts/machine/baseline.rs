use core::iter;

use futures::future;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use semver::Version;
use validated::Validated;
use zirbana_docker::{GROUP, Provision, RELEASE, provisioned};
use zirbana_ssh::Connection;

use crate::MachineError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Root,
    Grouped,
    Ungrouped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Docker(Provision),
    Git,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub login: Vec<u8>,
    pub release: Vec<u8>,
    pub running: u32,
    pub git: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub release: String,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub docker: Option<Installed>,
    pub login: Login,
    pub git: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn held(read: &Read) -> Held {
    let Read { login: printed, release, running, git } = read;
    let mut lines = printed.split(|byte| *byte == b'\n');
    let login = match (lines.next(), lines.next()) {
        (Some(b"0"), _) => Login::Root,
        (_, Some(groups)) if groups.split(u8::is_ascii_whitespace).any(|group| group == GROUP.as_bytes()) => Login::Grouped,
        (_, _) => Login::Ungrouped,
    };
    let release = String::from_utf8_lossy(release.trim_ascii()).into_owned();
    let docker = (!release.is_empty()).then_some(Installed { release, running: *running == 0 });
    Held { docker, login, git: *git == 0 }
}

#[must_use]
pub fn baseline(held: &Held) -> Vec<Step> {
    let docker = match held.docker.as_ref().map(|Installed { release, running }| (Version::parse(release), *running)) {
        None | Some((Err(semver::Error { .. }), _)) => Some(Provision::Install),
        Some((Ok(found), _)) if found.cmp_precedence(&RELEASE).is_lt() => Some(Provision::Install),
        Some((Ok(_), false)) => Some(Provision::Start),
        Some((Ok(_), true)) => None,
    };
    let join = match held.login {
        Login::Ungrouped => Some(Provision::Join),
        Login::Root | Login::Grouped => None,
    };
    let git = (!held.git).then_some(Step::Git);
    iter::chain([docker, join].into_iter().flatten().map(Step::Docker), git).collect()
}

pub async fn read(machine: &Connection) -> Result<Read, NEVec<MachineError>> {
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
    held.ok().map_err(|failures| failures.into_nonempty_iter().map(MachineError::from).collect())
}

pub async fn converged(machine: Connection, steps: &[Step]) -> Result<Connection, MachineError> {
    const GIT: &str = "if command -v apt-get > /dev/null; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq git; else dnf install -y -q git; fi";
    let mut reached = machine;
    for step in steps {
        reached = match step {
            Step::Docker(provision) => provisioned(reached, *provision).await?,
            Step::Git => {
                zirbana_ssh::succeeded(&reached, iter::chain(zirbana_ssh::RAISED, ["sh", "-c", GIT]), b"").await?;
                reached
            }
        };
    }
    Ok(reached)
}
