use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::process::Command;

use itertools::Itertools;
use semver::Version;
use serde::{Deserialize, Deserializer, de};
use zirbana_filesystem::Download;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

pub const RELEASE: Version = Version::new(29, 10, 2);

pub const GROUP: &str = "docker";

pub const INSTALLER: Download<'static> = Download {
    url: "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh",
    sha256: hex_literal::hex!("77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d"),
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Membership {
    Root,
    Effective,
    NextLogin,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "kebab-case")]
pub enum Change {
    Install,
    Start,
    AddToGroup,
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installation {
    #[serde(deserialize_with = "release")]
    pub release: Option<Version>,
    pub reachable: bool,
    pub cli: bool,
    pub service_active: bool,
    pub membership: Membership,
}

impl Installation {
    pub async fn observe(machine: &Machine, group: &str) -> Result<Self, MachineError> {
        const STATUS: &str = r#"
            group=$1 login=$2
            holds() { names=$(id -nG "$@") || exit $?; case " $names " in *" $group "*) ;; *) return 1;; esac; }
            if test "$(id -u)" = 0; then membership=root
            elif holds; then membership=effective
            elif holds -- "$login"; then membership=next-login
            else membership=absent; fi
            service() {
                if test -d /run/systemd/system; then
                    case $(systemctl is-active docker.service) in active) ;; inactive) systemctl is-active --quiet docker.socket;; *) return 1;; esac
                else
                    rc-service docker status
                fi
            }
            active=false cli=false reachable=false release=
            service >/dev/null 2>&1 && active=true
            command -v docker >/dev/null 2>&1 && cli=true
            if release=$(docker version --format '{{.Server.Version}}' 2>/dev/null) && test -n "$release"; then
                reachable=true
            elif command -v dockerd >/dev/null 2>&1; then
                release=$(dockerd --version) || exit $?
                release=${release#Docker version }
                release=${release%%,*}
            else
                release=
            fi
            printf '{"release":"%s","reachable":%s,"cli":%s,"serviceActive":%s,"membership":"%s"}' "$release" "$reachable" "$cli" "$active" "$membership"
        "#;
        let reply = machine.exec(shell(STATUS, [group, &machine.user().await?]), &[], Privilege::User).await?;
        machine.decode("Docker daemon and login state", &reply)
    }

    #[must_use]
    pub fn changes(&self, minimum: &Version) -> Vec<Change> {
        let install = !self.cli || self.release.as_ref().is_none_or(|release| release.cmp_precedence(minimum).is_lt());
        let start = install || (!self.reachable && !self.service_active);
        let join = !self.reachable && self.membership == Membership::Absent;
        let reconnect = !self.reachable && matches!(self.membership, Membership::Absent | Membership::NextLogin);
        [install.then_some(Change::Install), start.then_some(Change::Start), join.then_some(Change::AddToGroup), reconnect.then_some(Change::Reconnect)].into_iter().flatten().collect()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not {change} Docker{}", if completed.is_empty() { String::new() } else { format!(" (completed {})", completed.iter().format(", ")) })]
pub struct PreparationError {
    pub change: Change,
    pub completed: Vec<Change>,
    pub source: Box<MachineError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn release<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Version>, D::Error> {
    let stated = String::deserialize(deserializer)?.trim_ascii().trim_start_matches('v').replacen('~', "-", 1).replace('~', ".");
    (!stated.is_empty()).then(|| stated.parse().map_err(de::Error::custom)).transpose()
}

pub async fn prepare<E: core::error::Error + Send + Sync + 'static>(
    machine: &mut Machine,
    changes: &[Change],
    minimum: &Version,
    group: &str,
    mut installer: impl AsyncFnMut() -> Result<Vec<u8>, E>,
) -> Result<(), PreparationError> {
    const START: &str = r"
        test ! -d /run/systemd/system || exec systemctl enable --now docker.service
        if command -v rc-service >/dev/null 2>&1; then rc-update add docker default && exec rc-service docker start; fi
        printf '%s\n' 'Docker needs a running service or a supported service manager' >&2
        exit 1
    ";
    const JOIN: &str = r#"if command -v usermod >/dev/null 2>&1; then exec usermod -aG "$1" "$2"; else exec addgroup "$2" "$1"; fi"#;
    for (index, &change) in changes.iter().enumerate() {
        async {
            match change {
                Change::Install => {
                    let script = installer().await.map_err(|source| machine.failed(format!("fetch Docker installer for {minimum}"), Some(source.into())))?;
                    machine.install_packages(&shell(r#"exec sh -s -- --version "$1""#, [minimum.to_string()]), &script).await?;
                }
                Change::Start => drop(machine.exec(shell(START, [""; 0]), &[], Privilege::Root).await?),
                Change::AddToGroup => drop(machine.exec(shell(JOIN, [group, &machine.user().await?]), &[], Privilege::Root).await?),
                Change::Reconnect => *machine = machine.reconnect().await?,
            }
            Ok::<(), MachineError>(())
        }
        .await
        .map_err(|source| PreparationError { change, completed: changes.iter().copied().take(index).collect(), source: Box::new(source) })?;
    }
    Ok(())
}

pub fn with_group(group: &str, path: Option<&OsStr>, invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Command, shlex::QuoteError> {
    const LINE: &str = "GROUP_COMMAND";
    let words = invocation.into_iter().collect::<Vec<_>>();
    let search = match path {
        Some(path) => [b"PATH=".as_slice(), &shlex::bytes::try_quote(path.as_bytes())?, b" exec "].concat(),
        None => b"unset PATH; exec ".to_vec(),
    };
    let line = [format!("unset {LINE}; ").as_bytes(), &search, &shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_bytes()))?].concat();
    let mut command = Command::new("sg");
    command.args([group, "-c", &format!("exec /bin/sh -c 'eval \"${LINE}\"'")]).env(LINE, OsString::from_vec(line));
    Ok(command)
}
