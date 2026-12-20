use core::str::{self, Utf8Error};

use futures::future::Either;
use futures::{FutureExt, TryFutureExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use semver::Version;
use zirbana_docker::{GROUP, Provision, RELEASE, provisioned};
use zirbana_ssh::{Connection, SshError};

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

pub fn read(machine: &Connection) -> impl Future<Output = Result<Held, NEVec<MachineError>>> {
    const PROBE: &[&str] = &[
        "sh",
        "-c",
        concat!(
            r#"u=$(id -u) || exit $?; g=; [ "$u" = 0 ] || g=$(id -nG) || exit $?; "#,
            "v=; r=0; command -v docker >/dev/null 2>&1 && { systemctl is-active --quiet docker.service docker.socket >/dev/null 2>&1 & p=$!; ",
            r#"v=$(docker version --format "{{if .Server}}{{.Server.Version}}{{else}}{{.Client.Version}}{{end}}" 2>/dev/null); wait "$p" && r=1; }; "#,
            r#"command -v git >/dev/null 2>&1 && k=1 || k=0; printf "%s\0%s\0%s%s%s" "$u" "$v" "$r" "$k" "$g""#,
        ),
    ];
    fn split(bytes: &[u8]) -> (&[u8], &[u8]) { bytes.split_once(|&byte| byte == 0).unwrap_or((bytes, &[])) }
    zirbana_ssh::succeeded(machine, PROBE, b"").map(move |output| {
        output
            .map_err(MachineError::from)
            .and_then(|bytes| {
                let (user, rest) = split(&bytes);
                let uid =
                    u32::from_ascii_bytes(user.trim_ascii()).map_err(|source| MachineError::Uid { host: machine.host().to_owned(), printed: String::from_utf8_lossy(user).into_owned(), source })?;
                let (release, tail) = split(rest);
                let release = release.trim_ascii();
                let (running, git, groups) = match tail {
                    [running, git, groups @ ..] => (*running == b'1', *git == b'1', groups),
                    _ => (false, false, [].as_slice()),
                };
                Ok(Held {
                    docker: match (!release.is_empty()).then(|| str::from_utf8(release).map(Version::parse)) {
                        Some(Ok(Ok(release))) => Some(Installed { release, running }),
                        None | Some(Ok(Err(semver::Error { .. })) | Err(Utf8Error { .. })) => None,
                    },
                    login: match uid {
                        0 => Login::Root,
                        _ if groups.split(u8::is_ascii_whitespace).any(|group| group == GROUP.as_bytes()) => Login::Grouped,
                        _ => Login::Ungrouped,
                    },
                    git,
                })
            })
            .map_err(NEVec::new)
    })
}

#[must_use]
pub fn plan(held: &Held) -> Vec<Step> {
    const INSTALL: Step = Step::Docker(Provision::Install);
    const START: Step = Step::Docker(Provision::Start);
    const JOIN: Step = Step::Docker(Provision::Join);
    let current = held.docker.as_ref().and_then(|Installed { release, running }| release.cmp_precedence(&RELEASE).is_ge().then_some(*running));
    match (current, held.login, held.git) {
        (Some(true), Login::Root | Login::Grouped, true) => [].as_slice(),
        (Some(true), Login::Root | Login::Grouped, false) => &[Step::Git],
        (Some(true), Login::Ungrouped, true) => &[JOIN],
        (Some(true), Login::Ungrouped, false) => &[JOIN, Step::Git],
        (Some(false), Login::Root | Login::Grouped, true) => &[START],
        (Some(false), Login::Root | Login::Grouped, false) => &[START, Step::Git],
        (Some(false), Login::Ungrouped, true) => &[START, JOIN],
        (Some(false), Login::Ungrouped, false) => &[START, JOIN, Step::Git],
        (None, Login::Root | Login::Grouped, true) => &[INSTALL],
        (None, Login::Root | Login::Grouped, false) => &[INSTALL, Step::Git],
        (None, Login::Ungrouped, true) => &[INSTALL, JOIN],
        (None, Login::Ungrouped, false) => &[INSTALL, JOIN, Step::Git],
    }
    .to_vec()
}

pub fn install_git(machine: &Connection) -> impl Future<Output = Result<(), SshError>> {
    const GIT: &[&str] = &{
        let [bin, flag, body, arg] = zirbana_ssh::RAISED;
        let install = "command -v apt-get >/dev/null && { apt-get update -qq && export DEBIAN_FRONTEND=noninteractive && exec apt-get install -y -qq git; exit $?; }; exec dnf install -y -q git";
        ["sh", "-c", r#"command -v git >/dev/null 2>&1 || exec "$@""#, "sh", bin, flag, body, arg, "sh", "-c", install]
    };
    zirbana_ssh::succeeded(machine, GIT, b"").map_ok(drop)
}

pub fn converge(machine: Connection, steps: &[Step]) -> impl Future<Output = Result<Connection, MachineError>> {
    async fn git(reached: Connection) -> Result<Connection, MachineError> { install_git(&reached).await.map(|()| reached).map_err(MachineError::from) }
    stream::iter(steps.iter().copied().map(Ok)).try_fold(machine, |reached, step| match step {
        Step::Docker(provision) => Either::Left(provisioned(reached, provision).err_into()),
        Step::Git => Either::Right(git(reached)),
    })
}
