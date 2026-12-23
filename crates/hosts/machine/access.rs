use core::time::Duration;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use backon::{ExponentialBuilder, RetryableWithContext};
use semver::Version;
use serde::Serialize;
use tokio::time::timeout;
use zirbana_ssh::SshError;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;

use crate::errors::MachineError;

pub async fn home(connection: &Connection) -> Result<PathBuf, MachineError> {
    let bytes = connection.exec(["sh", "-c", r#"printf '%s' "$HOME""#], &[], Privilege::Login).await?;
    let home = PathBuf::from(OsString::from_vec(bytes));
    home.is_absolute().then_some(home).ok_or_else(|| MachineError::reading(connection, "absolute login home"))
}

// --- [DOCKER] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerMembership {
    Root,
    Active,
    Pending,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum DockerChange {
    Install,
    Start,
    Join,
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerState {
    pub release: Option<Version>,
    pub reachable: bool,
    pub cli: bool,
    pub service_active: bool,
    pub membership: DockerMembership,
}

impl DockerState {
    pub async fn observe(connection: &Connection, group: &str) -> Result<Self, MachineError> {
        const STATUS: &str = r#"
            export LC_ALL=C PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
            uid=$(id -u) || exit $?
            membership=root
            if [ "$uid" != 0 ]; then
                groups=$(id -nG) || exit $?
                case " $groups " in
                    *" $1 "*) membership=active;;
                    *)
                        configured=$(id -nG -- "$2") || exit $?
                        case " $configured " in *" $1 "*) membership=pending;; *) membership=missing;; esac
                        ;;
                esac
            fi
            service() {
                if [ -d /run/systemd/system ]; then
                    case "$(systemctl is-active docker.service 2>/dev/null)" in
                        active) return 0;;
                        inactive) systemctl is-active --quiet docker.socket;;
                        *) return 1;;
                    esac
                elif command -v rc-service >/dev/null 2>&1; then
                    rc-service docker status
                else
                    return 1
                fi
            }
            service >/dev/null 2>&1 &
            manager=$!
            cli=0 reachable=0 release=
            if command -v docker >/dev/null 2>&1; then
                cli=1
                release=$(docker version --format '{{.Server.Version}}' 2>/dev/null) && reachable=1
            fi
            if [ "$reachable" = 0 ]; then
                release=
                if command -v dockerd >/dev/null 2>&1; then
                    release=$(dockerd --version) || exit $?
                    release=${release#Docker version }
                    release=${release%%,*}
                fi
            fi
            active=0
            wait "$manager" && active=1
            printf '%s\0' "$release" "$reachable" "$cli" "$active" "$membership"
        "#;
        let reply = connection.exec(["sh", "-c", STATUS, "sh", group, connection.user()], &[], Privilege::Login).await?;
        let field = "Docker daemon and login state";
        let malformed = || MachineError::reading(connection, field);
        let text = str::from_utf8(&reply).map_err(|source| MachineError::decoding(connection, field, source))?;
        let mut fields = text.strip_suffix('\0').ok_or_else(malformed)?.split('\0');
        let [release, reachable, cli, active, membership] = fields.next_chunk().map_err(|_| malformed())?;
        fields.next().is_none().ok_or_else(malformed)?;
        let flag = |value| match value {
            "1" => Ok(true),
            "0" => Ok(false),
            _ => Err(malformed()),
        };
        let reachable = flag(reachable)?;
        let release = match release.trim_ascii().trim_start_matches('v') {
            "" if !reachable => None,
            raw => Some(
                Version::parse(raw)
                    .or_else(|original| match raw.split_once('~') {
                        Some((head, tail)) => {
                            let separator = if head.contains(['-', '+']) { '.' } else { '-' };
                            Version::parse(&format!("{head}{separator}{}", tail.replace('~', ".")))
                        }
                        None => Err(original),
                    })
                    .map_err(|source| MachineError::decoding(connection, format!("Docker daemon release `{raw}`"), source))?,
            ),
        };
        let membership = match membership {
            "root" => Ok(DockerMembership::Root),
            "active" => Ok(DockerMembership::Active),
            "pending" => Ok(DockerMembership::Pending),
            "missing" => Ok(DockerMembership::Missing),
            _ => Err(malformed()),
        }?;
        Ok(Self { release, reachable, cli: flag(cli)?, service_active: flag(active)?, membership })
    }

    #[must_use]
    pub fn changes(&self, minimum: &Version) -> Vec<DockerChange> {
        let install = !self.cli || self.release.as_ref().is_none_or(|release| release.cmp_precedence(minimum).is_lt());
        let start = install || (!self.reachable && !self.service_active);
        let join = !self.reachable && self.membership == DockerMembership::Missing;
        let reconnect = !self.reachable && matches!(self.membership, DockerMembership::Missing | DockerMembership::Pending);
        [install.then_some(DockerChange::Install), start.then_some(DockerChange::Start), join.then_some(DockerChange::Join), reconnect.then_some(DockerChange::Reconnect)]
            .into_iter()
            .flatten()
            .collect()
    }
}

pub async fn prepare_docker<E: core::error::Error + Send + Sync + 'static>(
    connection: &mut Connection,
    changes: &[DockerChange],
    minimum: &Version,
    group: &str,
    mut installer: impl AsyncFnMut() -> Result<Vec<u8>, E>,
) -> Result<(), MachineError> {
    const START: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        if [ -d /run/systemd/system ]; then
            exec systemctl enable --now docker.service
        elif command -v rc-service >/dev/null 2>&1; then
            rc-update add docker default && exec rc-service docker start
        fi
        printf '%s\n' 'Docker needs a running service or a supported service manager' >&2
        exit 1
    "#;
    const JOIN: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        if command -v usermod >/dev/null 2>&1; then
            exec usermod -aG "$1" "$2"
        fi
        exec addgroup "$2" "$1"
    "#;
    for (index, &change) in changes.iter().enumerate() {
        async {
            match change {
                DockerChange::Install => {
                    let script = installer().await.map_err(|source| MachineError::Unavailable {
                        host: connection.host().to_owned(),
                        operation: format!("fetch Docker installer for {minimum}"),
                        source: Some(Box::new(source)),
                    })?;
                    connection.exec(["sh", "-s", "--", "--version", &minimum.to_string()], &script, Privilege::Root).await?;
                }
                DockerChange::Start => drop(connection.exec(["sh", "-c", START], &[], Privilege::Root).await?),
                DockerChange::Join => drop(connection.exec(["sh", "-c", JOIN, "sh", group, connection.user()], &[], Privilege::Root).await?),
                DockerChange::Reconnect => *connection = connection.reconnect().await?,
            }
            Ok::<(), MachineError>(())
        }
        .await
        .map_err(|source| MachineError::Preparation { change, completed: changes.iter().copied().take(index).collect(), source: Box::new(source) })?;
    }
    Ok(())
}

// --- [PACKAGES] ------------------------------------------------------------------------

pub async fn ensure_program(connection: &Connection, program: &str, package: &str) -> Result<(), MachineError> {
    const PRESENT: &str = r#"PATH="/usr/sbin:/sbin${PATH:+:$PATH}" command -v -- "$1""#;
    const INSTALL: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        command -v -- "$1" >/dev/null && exit 0
        manager=$(command -v apt-get || command -v dnf || command -v yum || command -v apk || command -v zypper || command -v pacman)
        case "${manager##*/}" in
            apt-get) apt-get -o DPkg::Lock::Timeout=60 update -qq && DEBIAN_FRONTEND=noninteractive exec apt-get -o DPkg::Lock::Timeout=60 install -y -qq -- "$2";;
            dnf|yum) exec "$manager" install -y -q -- "$2";;
            apk) exec apk add --no-cache -- "$2";;
            zypper) exec zypper --non-interactive install -- "$2";;
            pacman) exec pacman --noconfirm --needed -S -- "$2";;
            *) printf 'no supported package manager for %s\n' "$2" >&2; exit 127;;
        esac
    "#;
    let present = connection.run(["sh", "-c", PRESENT, "sh", program], &[], Privilege::Login).await?;
    match present.status {
        0 => Ok(()),
        1 | 127 => {
            connection.exec(["sh", "-c", INSTALL, "sh", program, package], &[], Privilege::Root).await?;
            connection.exec(["sh", "-c", PRESENT, "sh", program], &[], Privilege::Login).await.map(drop).map_err(MachineError::from)
        }
        _ => present.require_success(connection.host(), || format!("locate program `{program}`")).map(drop).map_err(MachineError::from),
    }
}

// --- [FIRST_BOOT] ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum CloudInit {
    Absent,
    Complete,
    Degraded { detail: String },
}

pub async fn wait_cloud_init(connection: &mut Connection, within: Duration) -> Result<CloudInit, MachineError> {
    let host = connection.host().to_owned();
    let max_delay = Duration::from_secs(30).min(within / 4);
    let waiting = async {
        match cloud_init(connection).await {
            Ok(status) => Ok(status),
            Err(source) if source.is_boot_transient() =>
                wait_after_reconnect.retry(ExponentialBuilder::default().with_jitter().with_max_delay(max_delay).without_max_times()).when(SshError::is_boot_transient).context(connection).await.1,
            Err(source) => Err(source),
        }
    };
    timeout(within, waiting).await.map_err(|_| MachineError::Timeout { host, operation: "cloud-init readiness" })?.map_err(MachineError::from)
}

async fn wait_after_reconnect(connection: &mut Connection) -> (&mut Connection, Result<CloudInit, SshError>) {
    let status = match connection.reconnect().await {
        Ok(renewed) => {
            *connection = renewed;
            cloud_init(connection).await
        }
        Err(source) => Err(source),
    };
    (connection, status)
}

async fn cloud_init(connection: &Connection) -> Result<CloudInit, SshError> {
    const WAIT: &str = r#"
        export LC_ALL=C PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        command -v cloud-init >/dev/null 2>&1 || exit 127
        exec cloud-init status --wait --long
    "#;
    let response = connection.run(["sh", "-c", WAIT], &[], Privilege::Login).await?;
    match response.status {
        0 => Ok(CloudInit::Complete),
        2 => Ok(CloudInit::Degraded { detail: combined(response.stdout, &response.stderr) }),
        127 if response.stderr.is_empty() && response.stdout.is_empty() => Ok(CloudInit::Absent),
        status => Err(SshError::Exited {
            host: connection.host().to_owned(),
            command: "cloud-init status --wait --long".to_owned(),
            status,
            said: combined(response.stdout, &response.stderr),
        }),
    }
}

fn combined(mut stdout: Vec<u8>, stderr: &[u8]) -> String {
    if !stdout.is_empty() && !stdout.ends_with(b"\n") && !stderr.is_empty() {
        stdout.push(b'\n');
    }
    stdout.extend_from_slice(stderr);
    String::from_utf8_lossy_owned(stdout)
}
