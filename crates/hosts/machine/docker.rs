use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use backon::{ConstantBuilder, Retryable};
use itertools::Itertools;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zirbana_filesystem::Download;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::files::Content;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

pub const RELEASE: Version = Version::new(29, 10, 2);

pub const GROUP: &str = "docker";

pub const INSTALLER: Download<'static> = Download {
    url: "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh",
    sha256: hex_literal::hex!("77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d"),
};

const SOCKET: &str = "unix:///var/run/docker.sock";

pub(crate) const PACKAGES: [&str; 8] =
    ["docker-ce", "docker-ce-cli", "containerd.io", "docker-compose-plugin", "docker-ce-rootless-extras", "docker-buildx-plugin", "docker-model-plugin", "docker-sbx"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INSTALLATION]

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
            case $client in 'Docker version '*) server=$(timeout 10 docker --host "$2" version --format '{{.Server.Version}}');; esac
            printf '%s\0' "$(id -u)" "$(id -nG)" "$(id -nG -- "$1")" "$client" "$server" "${server:-$(dockerd --version)}" "$(service)""#;
        let reply = machine.exec(shell(FACTS, [machine.user().await?.as_str(), SOCKET]), &[], Privilege::User).await?;
        let facts = machine.nul_records(SUBJECT, &reply)?.pop().ok_or_else(|| machine.malformed(SUBJECT, None))?;
        let [user, session_groups, account_groups, client, server, release, services] = facts.map(String::from_utf8_lossy);
        let is_member = |groups: &str| groups.split_ascii_whitespace().any(|name| name == group);
        let release = release.trim_start_matches("Docker version ").split(',').next().filter(|release| !release.is_empty());
        Ok(Self {
            release: release.map(|release| version(release).map_err(|source| machine.malformed(format!("Docker release `{release}`"), Some(source.into())))).transpose()?,
            cli: client.starts_with("Docker version "),
            daemon: match (&*server, services.lines().collect::<Vec<_>>().as_slice()) {
                ("", ["active", ..] | ["inactive", "active"]) => Daemon::Running,
                ("", _) => Daemon::Stopped,
                _ => Daemon::Answering,
            },
            membership: match &*user {
                "0" => Membership::Effective,
                _ if is_member(&session_groups) => Membership::Effective,
                _ if is_member(&account_groups) => Membership::NextLogin,
                _ => Membership::Absent,
            },
        })
    }

    #[must_use]
    pub fn changes(&self, minimum: &Version) -> Vec<Change> {
        let software: &[Change] = match (&self.release, self.daemon) {
            (None, _) => &[Change::Install, Change::Start],
            (Some(release), _) if !self.cli || release.cmp_precedence(minimum).is_lt() => &[Change::Update, Change::Start],
            (Some(_), Daemon::Stopped) => &[Change::Start],
            (Some(_), Daemon::Running | Daemon::Answering) => &[],
        };
        let access: &[Change] = match (self.daemon, self.membership) {
            (Daemon::Answering, _) | (_, Membership::Effective) => &[],
            (Daemon::Running | Daemon::Stopped, Membership::NextLogin) => &[Change::Reconnect],
            (Daemon::Running | Daemon::Stopped, Membership::Absent) => &[Change::AddToGroup, Change::Reconnect],
        };
        [software, access].concat()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not {change} Docker")]
pub struct PreparationError {
    pub change: Change,
    pub source: Box<MachineError>,
}

// --- [REGISTRIES]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registries {
    pub http: BTreeSet<String>,
    pub authorities: BTreeMap<String, String>,
}

impl Registries {
    pub fn hosts(&self) -> impl Iterator<Item = &String> { self.http.iter().chain(self.authorities.keys()) }

    pub async fn missing(&self, machine: &Machine) -> Result<Self, MachineError> {
        const REGISTRIES: [&str; 6] = ["docker", "--host", SOCKET, "info", "--format", "{{json .RegistryConfig.IndexConfigs}}"];
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Registry {
            secure: bool,
        }
        let Some(_) = self.hosts().next() else { return Ok(Self::default()) };
        let paths = self.authorities.keys().map(|host| certificate(host)).collect::<Vec<_>>();
        let (registries, certificates) = tokio::join!(machine.exec(REGISTRIES, &[], Privilege::User), machine.read_all(paths.iter().map(PathBuf::as_path), Privilege::Root));
        let (registries, certificates) = (machine.decode::<BTreeMap<String, Registry>>("registries of Docker", &registries?)?, certificates?);
        let is_encrypted = |host: &&String| registries.get(*host).is_none_or(|registry| registry.secure);
        let is_untrusted = |(host, authority): &(&String, &String)| certificates.get(&certificate(host)).is_none_or(|trusted| trusted != authority.as_bytes());
        Ok(Self {
            http: self.http.iter().filter(is_encrypted).cloned().collect(),
            authorities: self.authorities.iter().filter(is_untrusted).map(|(host, authority)| (host.clone(), authority.clone())).collect(),
        })
    }

    pub async fn allow(&self, machine: &Machine) -> Result<(), MachineError> {
        const SETTINGS: &str = "/etc/docker/daemon.json";
        const RELOAD: &str = "
            test ! -d /run/systemd/system || exec systemctl reload docker.service
            exec rc-service docker reload";
        const RELOAD_RETRY: ConstantBuilder = ConstantBuilder::new().with_delay(Duration::from_millis(500)).with_max_times(20);
        #[derive(Default, Deserialize, Serialize)]
        struct Settings {
            #[serde(rename = "insecure-registries", default)]
            http: BTreeSet<String>,
            #[serde(flatten)]
            others: Map<String, Value>,
        }
        let settings_file = |bytes: Vec<u8>| (Path::new(SETTINGS), Content::file(bytes, 0o600));
        let Self { http, authorities } = self.missing(machine).await?;
        machine.place(authorities.into_iter().map(|(host, authority)| (certificate(&host), Content::file(authority.into_bytes(), 0o644))), Privilege::Root).await?;
        let Some(_) = http.first() else { return Ok(()) };
        let former = machine.read(Path::new(SETTINGS), Privilege::Root).await?;
        let settings = former.as_deref().filter(|text| !text.trim_ascii().is_empty()).map(|text| machine.decode::<Settings>("`/etc/docker/daemon.json`", text)).transpose()?.unwrap_or_default();
        let settings = Settings { http: &settings.http | &http, ..settings };
        let settings = serde_json::to_vec_pretty(&settings).map_err(|source| machine.failed("state the registries of Docker", Some(source.into())))?;
        machine.place([settings_file(settings)], Privilege::Root).await?;
        let reload = async {
            machine.exec(shell(RELOAD, [""; 0]), &[], Privilege::Root).await?;
            let confirm = async || match self.missing(machine).await?.http {
                missing if missing.is_empty() => Ok(()),
                missing => Err(machine.failed(
                    format!("reach {} over HTTP, as Docker did not take up its `daemon.json`. Look for `--insecure-registry` among the flags of its service", missing.iter().format(", ")),
                    None,
                )),
            };
            confirm.retry(RELOAD_RETRY).when(|failure| matches!(failure, MachineError::Failed { .. })).await
        };
        let Err(refused) = reload.await else { return Ok(()) };
        let former = former.map_or((Path::new(SETTINGS), Content::Absent), settings_file);
        Err(match machine.place([former], Privilege::Root).await {
            Ok(_) => refused,
            Err(failure) => machine.failed(format!("put back `{SETTINGS}`, as {failure}"), Some(refused.into())),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn prepare(machine: &mut Machine, changes: &[Change], minimum: &Version, group: &str, receipt: &Path, within: Duration) -> Result<(), PreparationError> {
    for &change in changes {
        change.perform(machine, minimum, group, receipt, within).await.map_err(|source| PreparationError { change, source: Box::new(source) })?;
    }
    Ok(())
}

impl Change {
    async fn perform(self, machine: &mut Machine, minimum: &Version, group: &str, receipt: &Path, within: Duration) -> Result<(), MachineError> {
        const START: &str = r"
            test ! -d /run/systemd/system || exec systemctl enable --now docker.service
            if command -v rc-service >/dev/null 2>&1; then rc-update add docker default && exec rc-service docker start; fi
            printf '%s\n' 'Docker needs a running service or a supported service manager' >&2
            exit 1";
        const JOIN: &str = r#"if command -v usermod >/dev/null 2>&1; then exec usermod -aG "$1" "$2"; else exec addgroup "$2" "$1"; fi"#;
        let install = async |host: &Machine, receipt: Option<&Path>| {
            let script = INSTALLER.read().await.map_err(|source| host.failed("fetch the Docker installer", Some(source.into())))?;
            host.place(receipt.map(|receipt| (receipt, Content::file(Vec::new(), 0o644))), Privilege::Root).await?;
            let release = minimum.to_string();
            host.wait_for_package_manager(async || host.run_package_command(["sh", "-s", "--", "--version", &release], &script).await, within).await
        };
        match self {
            Self::Install => install(machine, Some(receipt)).await,
            Self::Update => install(machine, None).await,
            Self::Start => machine.exec(shell(START, [""; 0]), &[], Privilege::Root).await.map(drop),
            Self::AddToGroup => machine.exec(shell(JOIN, [group, &machine.user().await?]), &[], Privilege::Root).await.map(drop),
            Self::Reconnect => {
                *machine = machine.reconnect().await?;
                Ok(())
            }
        }
    }
}

pub async fn remove(machine: &Machine, receipt: &Path, within: Duration) -> Result<(), MachineError> {
    const REPOSITORY: [&str; 3] = ["/etc/apt/sources.list.d/docker.list", "/etc/apt/keyrings/docker.asc", "/etc/yum.repos.d/docker-ce.repo"];
    machine.remove_packages(&PACKAGES, within).await?;
    machine.place(REPOSITORY.map(Path::new).into_iter().chain([receipt]).map(|path| (path, Content::Absent)), Privilege::Root).await.map(drop)
}

fn certificate(host: &str) -> PathBuf { Path::new("/etc/docker/certs.d").join(host).join("ca.crt") }

fn version(release: &str) -> Result<Version, semver::Error> {
    let parts = release.trim_start_matches('v').split('.').map(|part| part.strip_prefix('0').filter(|rest| rest.starts_with(|digit: char| digit.is_ascii_digit())).unwrap_or(part));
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
