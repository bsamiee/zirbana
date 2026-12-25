use core::time::Duration;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::process::Command;

use futures::future::OptionFuture;
use itertools::Itertools;
use semver::Version;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Daemon {
    Answering,
    Running,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Membership {
    Effective,
    NextLogin,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "kebab-case")]
pub enum Change {
    Install,
    Update,
    Start,
    AddToGroup,
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub release: Option<Version>,
    pub cli: bool,
    pub daemon: Daemon,
    pub membership: Membership,
}

impl Installation {
    pub async fn observe(machine: &Machine, group: &str) -> Result<Self, MachineError> {
        const SUBJECT: &str = "Docker daemon and login state";
        const FACTS: &str = r#"
            exec 2>/dev/null
            service() {
                if test -d /run/systemd/system; then systemctl is-active docker.service docker.socket
                else rc-service docker status >&2 && echo active; fi
            }
            client=$(docker --version) server=
            case $client in 'Docker version '*) server=$(timeout 10 docker version --format '{{.Server.Version}}');; esac
            printf '%s\0' "$(id -u)" "$(id -nG)" "$(id -nG -- "$1")" "$client" "$server" "${server:-$(dockerd --version)}" "$(service)""#;
        let reply = machine.exec(shell(FACTS, [machine.user().await?]), &[], Privilege::User).await?;
        let facts = machine.records(SUBJECT, &reply)?.pop().ok_or_else(|| machine.malformed(SUBJECT, None))?;
        let [uid, held, granted, client, server, release, service] = facts.map(String::from_utf8_lossy);
        let is_in = |names: &str| names.split_ascii_whitespace().any(|name| name == group);
        let cli = client.starts_with("Docker version ");
        let stated = release.trim_start_matches("Docker version ").split(',').next().filter(|stated| !stated.is_empty());
        Ok(Self {
            release: stated.map(|stated| version(stated).map_err(|source| machine.malformed(format!("Docker release `{stated}`"), Some(source.into())))).transpose()?,
            cli,
            daemon: match service.lines().collect::<Vec<_>>().as_slice() {
                _ if !server.is_empty() => Daemon::Answering,
                ["active", ..] | ["inactive", "active"] => Daemon::Running,
                _ => Daemon::Stopped,
            },
            membership: match &*uid {
                uid if uid == "0" || is_in(&held) => Membership::Effective,
                _ if is_in(&granted) => Membership::NextLogin,
                _ => Membership::Absent,
            },
        })
    }

    #[must_use]
    pub fn changes(&self, minimum: &Version) -> Vec<Change> {
        let is_absent = self.release.is_none();
        let is_unfit = !self.cli || self.release.as_ref().is_none_or(|release| release.cmp_precedence(minimum).is_lt());
        let refused = self.daemon != Daemon::Answering;
        let steps = [
            (Change::Install, is_absent),
            (Change::Update, is_unfit && !is_absent),
            (Change::Start, is_unfit || self.daemon == Daemon::Stopped),
            (Change::AddToGroup, refused && self.membership == Membership::Absent),
            (Change::Reconnect, refused && self.membership != Membership::Effective),
        ];
        steps.into_iter().filter_map(|(change, needed)| needed.then_some(change)).collect()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not {change} Docker")]
pub struct PreparationError {
    pub change: Change,
    pub source: Box<MachineError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn prepare(machine: &mut Machine, changes: &[Change], minimum: &Version, group: &str, receipt: &Path, within: Duration) -> Result<(), PreparationError> {
    const START: &str = r"
        test ! -d /run/systemd/system || exec systemctl enable --now docker.service
        if command -v rc-service >/dev/null 2>&1; then rc-update add docker default && exec rc-service docker start; fi
        printf '%s\n' 'Docker needs a running service or a supported service manager' >&2
        exit 1
    ";
    const JOIN: &str = r#"if command -v usermod >/dev/null 2>&1; then exec usermod -aG "$1" "$2"; else exec addgroup "$2" "$1"; fi"#;
    for &change in changes {
        async {
            match change {
                Change::Install | Change::Update => {
                    OptionFuture::from((change == Change::Install).then(|| machine.write(receipt, b"", 0o644, Privilege::Root))).await.transpose()?;
                    let script = INSTALLER.read().await.map_err(|source| machine.failed("fetch the Docker installer", Some(source.into())))?;
                    machine.change_packages(r#"exec sh -s -- --version "$1""#, &minimum.to_string(), &script, within).await?;
                }
                Change::Start => drop(machine.exec(shell(START, [""; 0]), &[], Privilege::Root).await?),
                Change::AddToGroup => drop(machine.exec(shell(JOIN, [group, &machine.user().await?]), &[], Privilege::Root).await?),
                Change::Reconnect => *machine = machine.reconnect().await?,
            }
            Ok::<(), MachineError>(())
        }
        .await
        .map_err(|source| PreparationError { change, source: Box::new(source) })?;
    }
    Ok(())
}

pub async fn remove(machine: &Machine, receipt: &Path, within: Duration) -> Result<(), MachineError> {
    const REMOVE: &str = r#"
        set -- docker-ce docker-ce-cli containerd.io docker-compose-plugin docker-ce-rootless-extras docker-buildx-plugin docker-model-plugin docker-sbx
        if command -v dpkg-query >/dev/null 2>&1; then
            held=$(dpkg-query -W -f '${db:Status-Abbrev}${Package}\n' "$@" 2>/dev/null | sed -n 's/^.[^nc].//p')
            test -z "$held" || apt-get remove -y -qq -- $held || exit
        else
            manager=$(command -v dnf || command -v yum) || { printf '%s\n' 'Docker needs a supported package manager to go' >&2; exit 127; }
            held=$(rpm -q --qf '%{NAME}\n' "$@" | grep -v ' ')
            test -z "$held" || "$manager" --setopt=exit_on_lock=True remove -y -q $held || exit
        fi
        exec rm -f -- /etc/apt/sources.list.d/docker.list /etc/apt/keyrings/docker.asc /etc/yum.repos.d/docker-ce.repo"#;
    machine.change_packages(REMOVE, "", &[], within).await?;
    machine.remove(receipt, Privilege::Root).await
}

fn version(stated: &str) -> Result<Version, semver::Error> {
    let parts = stated.trim_start_matches('v').split('.').map(|part| part.strip_prefix('0').filter(|rest| rest.starts_with(|digit: char| digit.is_ascii_digit())).unwrap_or(part));
    parts.format(".").to_string().replace('~', "-").parse()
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
