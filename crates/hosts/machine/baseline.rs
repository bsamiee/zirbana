use core::iter;

use futures::{TryStreamExt as _, future, stream};
use nonempty_collections::NEVec;
use semver::Version;
use validated::Validated;
use zirbana_docker::{GROUP, Provision, RELEASE, provisioned};
use zirbana_ssh::{CommandOutput, Connection};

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
pub struct Installed {
    pub release: Version,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub docker: Option<Installed>,
    pub login: Login,
    pub git: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(machine: &Connection) -> Result<Held, NEVec<MachineError>> {
    let (uid, groups, cli, systemd, command) = Box::pin(future::join5(
        zirbana_ssh::succeeded(machine, ["id", "-u"], b""),
        zirbana_ssh::succeeded(machine, ["id", "-nG"], b""),
        zirbana_ssh::ran(machine, ["docker", "version", "--format", "{{.Client.Version}}"], b""),
        zirbana_ssh::ran(machine, ["systemctl", "is-active", "--quiet", "docker.service", "docker.socket"], b""),
        zirbana_ssh::ran(machine, ["sh", "-c", "command -v git"], b""),
    ))
    .await;
    let uid = uid.map_err(MachineError::from).and_then(|printed| {
        let printed = String::from_utf8_lossy_owned(printed);
        printed.trim_ascii().parse::<u32>().map_err(|source| MachineError::Uid { host: machine.host().to_owned(), printed, source })
    });
    let login = Validated::from(uid).map2(Validated::from(groups.map_err(MachineError::from)), |uid, groups| match uid {
        0 => Login::Root,
        _ if groups.split(u8::is_ascii_whitespace).any(|group| group == GROUP.as_bytes()) => Login::Grouped,
        _ => Login::Ungrouped,
    });
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A release no semver reads, an absent `docker` printing none among them, is one the baseline installs over"))]
    let release = cli.map_err(MachineError::from).map(|CommandOutput { stdout, stderr: _, status: _ }| Version::parse(String::from_utf8_lossy(&stdout).trim_ascii()).ok());
    let running = Validated::from(systemd.map_err(MachineError::from));
    let found = Validated::from(command.map_err(MachineError::from));
    let held = login.map4(Validated::from(release), running, found, |login, release, running, git| Held {
        docker: release.map(|release| Installed { release, running: running.status == 0 }),
        login,
        git: git.status == 0,
    });
    held.ok()
}

#[must_use]
pub fn plan(held: &Held) -> Vec<Step> {
    let docker = match &held.docker {
        None => Some(Provision::Install),
        Some(Installed { release, running: _ }) if release.cmp_precedence(&RELEASE).is_lt() => Some(Provision::Install),
        Some(Installed { release: _, running: false }) => Some(Provision::Start),
        Some(Installed { release: _, running: true }) => None,
    };
    let join = match held.login {
        Login::Ungrouped => Some(Provision::Join),
        Login::Root | Login::Grouped => None,
    };
    let git = (!held.git).then_some(Step::Git);
    iter::chain([docker, join].into_iter().flatten().map(Step::Docker), git).collect()
}

pub async fn converge(machine: Connection, steps: &[Step]) -> Result<Connection, MachineError> {
    const GIT: &str = "if command -v apt-get > /dev/null; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq git; else dnf install -y -q git; fi";
    stream::iter(steps.iter().map(Ok))
        .try_fold(machine, async |reached, step| match step {
            Step::Docker(provision) => Ok(provisioned(reached, *provision).await?),
            Step::Git => {
                zirbana_ssh::succeeded(&reached, iter::chain(zirbana_ssh::RAISED, ["sh", "-c", GIT]), b"").await?;
                Ok(reached)
            }
        })
        .await
}
