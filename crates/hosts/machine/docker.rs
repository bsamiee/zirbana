use core::{iter, time::Duration};
use std::io::ErrorKind;
use std::path::Path;

use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;
use semver::Version;
use zirbana_filesystem::Download;

use crate::commands::shell;
use crate::errors::MachineError;
use crate::facts::Distribution;
use crate::files::Content;
use crate::machine::Machine;
use crate::packages::{Conflicts, Package, PackageManager, PackageState, Repository, Software};

// --- [MODULES] -------------------------------------------------------------------------

mod registries;

// --- [VALUES] --------------------------------------------------------------------------

pub const RELEASE: Version = Version::new(29, 10, 2);

pub const GROUP: &str = "docker";

pub const INSTALLER: Download<'static> = Download {
    url: "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh",
    sha256: hex_literal::hex!("77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d"),
};

const SOCKET: &str = "unix:///var/run/docker.sock";

pub const DISTRIBUTED: [&str; 6] = ["docker.io", "docker-compose-v2", "moby-engine", "docker-cli", "containerd", "runc"];

pub const PACKAGES: [&str; 7] = ["docker-ce", "docker-ce-cli", "docker-ce-rootless-extras", "containerd.io", "docker-buildx-plugin", "docker-compose-plugin", "docker-model-plugin"];

const SOFTWARE: Software<'static> = Software { name: "docker", packages: &PACKAGES, conflicts: Conflicts::Remove };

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
    AddClient,
    Start,
    AddToGroup,
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub release: Option<Version>,
    pub cli: bool,
    pub daemon: Daemon,
    pub group: String,
    pub membership: Membership,
}

impl Installation {
    pub async fn observe(machine: &Machine, group: &str) -> Result<Self, MachineError> {
        const SUBJECT: &str = "Docker daemon and login state";
        const FACTS: &str = r#"
            service() {
                if test -d /run/systemd/system; then systemctl is-active docker.service docker.socket
                else rc-service docker status >/dev/null && echo active; fi 2>/dev/null
            }
            client=$(docker --version 2>/dev/null) server=
            case $client in 'Docker version '*) server=$(timeout 10 docker --host "$1" version --format '{{.Server.Version}}' 2>/dev/null);; esac
            release=$server
            test -n "$release" || ! command -v dockerd >/dev/null || release=$(dockerd --version) || exit
            printf '%s\0' "$(id -u)" "$(id -nG)" "$(id -nG -- "$(id -un)")" "$client" "$server" "$release" "$(service)""#;
        let reply = machine.exec(shell(FACTS).args([SOCKET])).await?;
        let facts = machine.records(SUBJECT, &reply)?.pop().ok_or_else(|| machine.malformed(SUBJECT, None))?;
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
            group: group.to_owned(),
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
            (Some(release), _) if release.cmp_precedence(minimum).is_lt() => &[Change::Update, Change::Start],
            (Some(_), Daemon::Stopped) if !self.cli => &[Change::AddClient, Change::Start],
            (Some(_), Daemon::Running | Daemon::Answering) if !self.cli => &[Change::AddClient],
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

    pub async fn prepare(self, mut machine: Machine, minimum: &Version, receipt: &Path, within: Duration) -> Result<Machine, PreparationError> {
        for change in self.changes(minimum) {
            let performed = self.perform(change, &mut machine, minimum, receipt, within).await;
            performed.map_err(|source| PreparationError { change, source: Box::new(source) })?;
        }
        Ok(machine)
    }

    async fn perform(&self, change: Change, machine: &mut Machine, minimum: &Version, receipt: &Path, within: Duration) -> Result<(), MachineError> {
        const START: &str = r"
            test ! -d /run/systemd/system || exec systemctl enable --now docker.service
            if command -v rc-service >/dev/null 2>&1; then rc-update add docker default && exec rc-service docker start; fi
            printf '%s\n' 'Docker needs a running service or a supported service manager' >&2
            exit 1";
        const JOIN: &str = r#"if command -v usermod >/dev/null 2>&1; then exec usermod -aG "$1" "$2"; else exec addgroup "$2" "$1"; fi"#;
        match change {
            Change::Install => {
                machine.root().place([(receipt, Content::file(Vec::new(), 0o644))]).await?;
                install(machine, minimum, within).await
            }
            Change::Update => install(machine, minimum, within).await,
            Change::AddClient => machine.ensure_packages(&["docker-cli"], within).await,
            Change::Start => machine.root().exec(shell(START)).await.map(drop),
            Change::AddToGroup => machine.root().exec(shell(JOIN).args([&self.group, &machine.user().await?])).await.map(drop),
            Change::Reconnect => {
                *machine = machine.reconnect().await?;
                Ok(())
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("could not {change} Docker")]
pub struct PreparationError {
    pub change: Change,
    pub source: Box<MachineError>,
}

impl PreparationError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind { self.source.kind() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn install(machine: &Machine, release: &Version, within: Duration) -> Result<(), MachineError> {
    let manager = Distribution::observe(machine).await?.package_manager();
    let packages = PACKAGES.map(|package| match manager {
        Some(PackageManager::Apt) if package.starts_with("docker-ce") => format!("{package}=5:{release}-*"),
        Some(PackageManager::Dnf) if package.starts_with("docker-ce") => format!("{package}-{release}"),
        Some(_) | None => package.to_owned(),
    });
    Software { packages: &packages.each_ref().map(String::as_str), ..SOFTWARE }.install(machine, repository, within).await
}

pub async fn accept_forwarding(machine: &Machine, prefixes: impl IntoIterator<Item = IpNet>) -> Result<(), MachineError> { set_forwarding(machine, "ACCEPT", prefixes).await }

pub async fn drop_forwarding(machine: &Machine, prefixes: impl IntoIterator<Item = IpNet>) -> Result<(), MachineError> { set_forwarding(machine, "DROP", prefixes).await }

async fn set_forwarding(machine: &Machine, policy: &str, prefixes: impl IntoIterator<Item = IpNet>) -> Result<(), MachineError> {
    const SET: &str = r#"
        policy=$1
        shift
        for command in "$@"; do
            ! "$command" --wait --numeric --list DOCKER-USER > /dev/null 2>&1 || "$command" --wait --policy FORWARD "$policy" || exit
        done"#;
    let commands = prefixes.into_iter().map(|prefix| if prefix.addr().is_ipv4() { "iptables" } else { "ip6tables" }).unique();
    machine.root().exec(shell(SET).args(iter::chain([policy], commands))).await.map(drop)
}

pub async fn remove(machine: &Machine, receipt: &Path, within: Duration) -> Result<(), MachineError> {
    SOFTWARE.remove(machine, within).await?;
    machine.root().place([(receipt, Content::Absent)]).await.map(drop)
}

pub async fn is_partly_removed(machine: &Machine, receipt: &Path) -> Result<bool, MachineError> {
    let is_ours = !machine.root().observe::<()>([receipt]).await?.is_empty();
    let left = OptionFuture::from(is_ours.then(|| machine.packages())).await.transpose()?.unwrap_or_default();
    let is_daemon = |package: &&Package| PACKAGES.first().into_iter().chain(&DISTRIBUTED).any(|daemon| package.name == *daemon);
    let is_kept = left.iter().filter(is_daemon).any(|package| package.state != PackageState::Leaving);
    Ok(!is_kept && left.iter().any(|package| PACKAGES.contains(&package.name.as_str())))
}

fn repository(distribution: &Distribution) -> Option<Repository> {
    const DEBIAN: Download<'static> = Download { url: "https://download.docker.com/linux/debian/gpg", sha256: hex_literal::hex!("1500c1f56fa9e26b9b8f42452a553675796ade0807cdce11975eb98170b3a570") };
    const CENTOS: Download<'static> = Download { url: "https://download.docker.com/linux/centos/gpg", sha256: hex_literal::hex!("e6c650e0700b1bf4868b693b30761b926844befc8a0acb7ac0dd9b1faf1b7423") };
    let address = |family: &str| format!("https://download.docker.com/linux/{family}");
    match distribution.package_manager()? {
        PackageManager::Apt => {
            let family = if distribution.is_like("ubuntu") { "ubuntu" } else { "debian" };
            Some(Repository::Apt { uri: address(family), suite: distribution.codename.clone()?, components: vec!["stable".to_owned()], key: DEBIAN })
        }
        PackageManager::Dnf => {
            let family = if distribution.id == "fedora" { "fedora" } else { "centos" };
            Some(Repository::Dnf { base_url: format!("{}/$releasever/$basearch/stable", address(family)), key: CENTOS })
        }
        PackageManager::Apk | PackageManager::Pacman | PackageManager::Zypper => None,
    }
}

fn version(release: &str) -> Result<Version, semver::Error> {
    let parts = release.trim_start_matches('v').split('.').map(|part| part.strip_prefix('0').filter(|rest| rest.starts_with(|digit: char| digit.is_ascii_digit())).unwrap_or(part));
    parts.format(".").to_string().replace('~', "-").parse()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use registries::{Configuration, Registries};
