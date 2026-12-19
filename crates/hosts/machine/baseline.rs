use core::str::{self, Utf8Error};

use futures::{TryStreamExt, stream};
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

pub async fn read(machine: &Connection) -> Result<Held, NEVec<MachineError>> {
    const PROBE: &str = concat!(
        r#"u=$(id -u) || exit $?; g=; [ "$u" = 0 ] || g=$(id -nG) || exit $?; "#,
        r#"v=; command -v docker >/dev/null 2>&1 && v=$(docker version --format "{{if .Server}}{{.Server.Version}}{{else}}{{.Client.Version}}{{end}}" 2>/dev/null); "#,
        r#"[ -n "$v" ] && systemctl is-active --quiet docker.service docker.socket 2>/dev/null && r=1 || r=0; "#,
        r#"command -v git >/dev/null 2>&1 && k=1 || k=0; printf "%s\0%s\0%s\0%s%s" "$u" "$g" "$v" "$r" "$k""#,
    );
    fn field(bytes: &[u8]) -> (&[u8], &[u8]) { bytes.split_once(|&byte| byte == 0).unwrap_or((bytes, &[])) }
    let output = zirbana_ssh::succeeded(machine, ["sh", "-c", PROBE].as_slice(), b"").await.map_err(|source| NEVec::new(source.into()))?;
    let (user, rest) = field(&output);
    let (groups, rest) = field(rest);
    let (release, flags) = field(rest);
    let printed = String::from_utf8_lossy(user);
    let uid = printed.trim_ascii().parse::<u32>().map_err(|source| NEVec::new(MachineError::Uid { host: machine.host().to_owned(), printed: printed.into_owned(), source }))?;
    Ok(Held {
        docker: match str::from_utf8(release.trim_ascii()).map(Version::parse) {
            Ok(Ok(release)) => Some(Installed { release, running: matches!(flags, [b'1', _]) }),
            Ok(Err(semver::Error { .. })) | Err(Utf8Error { .. }) => None,
        },
        login: match uid {
            0 => Login::Root,
            _ if groups.split(u8::is_ascii_whitespace).any(|group| group == GROUP.as_bytes()) => Login::Grouped,
            _ => Login::Ungrouped,
        },
        git: matches!(flags, [_, b'1']),
    })
}

#[must_use]
pub fn plan(held: &Held) -> Vec<Step> {
    let docker = match &held.docker {
        Some(Installed { release, running }) if release.cmp_precedence(&RELEASE).is_ge() => (!running).then_some(Step::Docker(Provision::Start)),
        None | Some(Installed { release: _, running: _ }) => Some(Step::Docker(Provision::Install)),
    };
    let join = match held.login {
        Login::Ungrouped => Some(Step::Docker(Provision::Join)),
        Login::Root | Login::Grouped => None,
    };
    [docker, join, (!held.git).then_some(Step::Git)].into_iter().flatten().collect()
}

pub async fn install_git(machine: &Connection) -> Result<(), SshError> {
    const GIT: &[&str] = &{
        let [bin, flag, body, arg] = zirbana_ssh::RAISED;
        let install = "if command -v apt-get >/dev/null; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq git; else exec dnf install -y -q git; fi";
        ["sh", "-c", r#"command -v git >/dev/null 2>&1 || exec "$@""#, "sh", bin, flag, body, arg, "sh", "-c", install]
    };
    zirbana_ssh::succeeded(machine, GIT, b"").await.map(drop)
}

pub async fn converge(machine: Connection, steps: &[Step]) -> Result<Connection, MachineError> {
    stream::iter(steps.iter().copied().map(Ok))
        .try_fold(machine, async |reached, step| match step {
            Step::Docker(provision) => provisioned(reached, provision).await.map_err(MachineError::from),
            Step::Git => install_git(&reached).await.map(|()| reached).map_err(MachineError::from),
        })
        .await
}
