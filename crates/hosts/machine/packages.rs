use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::path::Path;

use itertools::Itertools;
use sha2::{Digest, Sha256};
use zirbana_filesystem::Download;
use zirbana_terminal::process::ExitStatus;

use crate::commands::{detached, shell};
use crate::errors::MachineError;
use crate::facts::Distribution;
use crate::files::Content;
use crate::machine::{Machine, poll};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANAGERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Apt,
    Dnf,
    Apk,
    Pacman,
    Zypper,
}

impl PackageManager {
    const fn list(self) -> &'static str {
        match self {
            Self::Apt => r"exec dpkg-query --show --showformat='${db:Status-Want} ${db:Status-Status}\t${Package}\t${Architecture}\t${Version}\n'",
            Self::Dnf | Self::Zypper => r"exec rpm --query --all --queryformat='install installed\t%{NAME}\t%{ARCH}\t%{EVR}\n'",
            Self::Apk =>
                r#"
                printed=$(apk list --installed) || exit
                printf '%s\n' "$printed" |
                    awk 'match($1, /-[^-]*-r[0-9]+$/) { printf "install installed\t%s\t%s\t%s\n", substr($1, 1, RSTART - 1), $2, substr($1, RSTART + 1) }'"#,
            Self::Pacman =>
                r#"
                printed=$(pacman --query --info) || exit
                printf '%s\n' "$printed" |
                    awk -F ' *: ' '$1 == "Name" { name = $2 } $1 == "Version" { version = $2 } $1 == "Architecture" { printf "install installed\t%s\t%s\t%s\n", name, $2, version }'"#,
        }
    }

    const fn offered(self) -> &'static str {
        match self {
            Self::Apt =>
                r#"
                candidates() { apt-cache policy -- "$@" | awk '/^[^ ].*:$/ { name = substr($0, 1, length($0) - 1) } $1 == "Candidate:" && $2 != "(none)" { printf "%s\t%s\n", name, $2 }'; }
                is_whole() { test "$(printf '%s\n' "$offered" | grep -c .)" -ge "$1"; }
                offered=$(candidates "$@")
                is_whole "$#" || {
                    apt-get update -qq >&2
                    updated=$?
                    offered=$(candidates "$@")
                    is_whole "$#" || test "$updated" -eq 0 || exit "$updated"
                }
                printf '%s\n' "$offered""#,
            Self::Dnf => r#"exec dnf --quiet repoquery --latest-limit=1 --queryformat='%{name}\t%{evr}\n' "$@""#,
            Self::Apk =>
                r#"
                printed=$(apk list --update-cache --available -- "$@") || exit
                printf '%s\n' "$printed" | awk 'match($1, /-[^-]*-r[0-9]+$/) { printf "%s\t%s\n", substr($1, 1, RSTART - 1), substr($1, RSTART + 1) }'"#,
            Self::Pacman =>
                r#"
                pacman --sync --refresh >&2 || exit
                pacman --sync --info -- "$@" 2>/dev/null | awk -F ' *: ' '$1 == "Name" { name = $2 } $1 == "Version" { printf "%s\t%s\n", name, $2 }'"#,
            Self::Zypper =>
                r#"
                printed=$(zypper --non-interactive --quiet info -- "$@") || test "$?" -eq 104 || exit
                printf '%s\n' "$printed" | awk -F ' *: ' '$1 == "Name" { name = $2 } $1 == "Version" { printf "%s\t%s\n", name, $2 }'"#,
        }
    }

    const fn install(self, conflicts: Conflicts) -> &'static str {
        match (self, conflicts) {
            (Self::Apt, Conflicts::Refuse) => r#"apt-get update -qq || :; exec apt-get install -y -qq --no-remove -o Dpkg::Options::=--force-confold -- "$@""#,
            (Self::Apt, Conflicts::Remove) => r#"apt-get update -qq || :; exec apt-get install -y -qq -o Dpkg::Options::=--force-confold -- "$@""#,
            (Self::Dnf, Conflicts::Refuse) => r#"exec dnf --setopt=exit_on_lock=True install -y -q "$@""#,
            (Self::Dnf, Conflicts::Remove) => r#"exec dnf --setopt=exit_on_lock=True install -y -q --allowerasing "$@""#,
            (Self::Apk, Conflicts::Refuse | Conflicts::Remove) => r#"exec apk add --no-cache -- "$@""#,
            (Self::Pacman, Conflicts::Refuse | Conflicts::Remove) => r#"exec pacman --noconfirm --needed --sync -- "$@""#,
            (Self::Zypper, Conflicts::Refuse | Conflicts::Remove) => r#"exec zypper --non-interactive install -- "$@""#,
        }
    }

    const fn remove(self) -> &'static str {
        match self {
            Self::Apt => r#"exec apt-get remove -y -qq -- "$@""#,
            Self::Dnf => r#"exec dnf --setopt=exit_on_lock=True remove -y -q "$@""#,
            Self::Apk => r#"exec apk del -- "$@""#,
            Self::Pacman => r#"exec pacman --noconfirm --remove -- "$@""#,
            Self::Zypper => r#"exec zypper --non-interactive remove -- "$@""#,
        }
    }
}

impl Distribution {
    #[must_use]
    pub fn package_manager(&self) -> Option<PackageManager> {
        const FAMILIES: [(&str, PackageManager); 7] = [
            ("debian", PackageManager::Apt),
            ("ubuntu", PackageManager::Apt),
            ("fedora", PackageManager::Dnf),
            ("rhel", PackageManager::Dnf),
            ("alpine", PackageManager::Apk),
            ("arch", PackageManager::Pacman),
            ("suse", PackageManager::Zypper),
        ];
        FAMILIES.into_iter().find_map(|(family, manager)| self.is_like(family).then_some(manager))
    }
}

// --- [PACKAGES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Package {
    pub name: String,
    pub architecture: String,
    pub version: String,
    pub state: PackageState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PackageState {
    Installed,
    Unconfigured,
    Leaving,
}

impl Package {
    fn is_named(&self, specification: &str) -> bool {
        let architecture = specification.strip_prefix(self.name.as_str());
        architecture.is_some_and(|rest| rest.is_empty() || rest.strip_prefix([':', '.']) == Some(self.architecture.as_str()))
    }
}

struct Installed {
    distribution: Distribution,
    manager: PackageManager,
    packages: BTreeSet<Package>,
}

impl Installed {
    async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        let distribution = Distribution::observe(machine).await?;
        let manager = distribution.package_manager().ok_or_else(|| machine.failed(format!("manage packages on {distribution}, whose package manager is unknown"), None))?;
        let reply = machine.exec(shell(manager.list())).await?;
        let reply = str::from_utf8(&reply).map_err(|source| machine.malformed("list of packages", Some(source.into())))?;
        let packages = reply.lines().filter_map(|line| {
            let listed = line.split('\t').collect_array::<4>().and_then(|[state, name, architecture, version]| Some((state.split_once(' ')?, name, architecture, version)));
            let Some((state, name, architecture, version)) = listed else { return Some(Err(machine.malformed(format!("package `{line}`"), None))) };
            let state = match state {
                (_, "not-installed" | "config-files") => return None,
                (_, "installed") => PackageState::Installed,
                ("deinstall" | "purge", _) => PackageState::Leaving,
                (..) => PackageState::Unconfigured,
            };
            Some(Ok(Package { name: name.to_owned(), architecture: architecture.to_owned(), version: version.to_owned(), state }))
        });
        let packages = packages.collect::<Result<_, _>>()?;
        Ok(Self { distribution, manager, packages })
    }

    fn missing<'name>(&self, packages: &[&'name str]) -> Vec<&'name str> {
        packages.iter().copied().filter(|name| !self.packages.iter().any(|package| package.state == PackageState::Installed && package.is_named(name))).collect()
    }

    fn present<'name>(&self, packages: &[&'name str]) -> Vec<&'name str> { packages.iter().copied().filter(|name| self.packages.iter().any(|package| package.is_named(name))).collect() }
}

// --- [REPOSITORIES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repository {
    Apt { uri: String, suite: String, components: Vec<String>, key: Download<'static> },
    Dnf { base_url: String, key: Download<'static> },
}

impl Repository {
    async fn outdated(&self, machine: &Machine, name: &str, is_needed: bool) -> Result<Vec<(String, Content)>, MachineError> {
        const ARMOR: &[u8] = b"-----BEGIN PGP PUBLIC KEY BLOCK-----";
        let ([source, armored, binary], key) = match self {
            Self::Apt { key, .. } => (apt_files(name), key),
            Self::Dnf { key, .. } => (dnf_files(name), key),
        };
        let digests = machine.root().contents::<[u8; 32]>([&source, &armored, &binary].map(Path::new)).await?;
        let digest = |path: &str| digests.get(Path::new(path));
        if digest(&source).is_none() && (!is_needed || self.is_listed(machine).await?) {
            return Ok(Vec::new());
        }
        let (keyring, replaced) = match [&armored, &binary].into_iter().find(|keyring| digest(keyring) == Some(&key.sha256)) {
            Some(keyring) => (keyring, Vec::new()),
            None => {
                let bytes = key.read().await.map_err(|source| machine.failed(format!("read the signing key of {name}"), Some(source.into())))?;
                let (keyring, other) = if bytes.trim_ascii_start().starts_with(ARMOR) { (&armored, &binary) } else { (&binary, &armored) };
                (keyring, vec![(keyring.clone(), Content::file(bytes, 0o644)), (other.clone(), Content::Absent)])
            }
        };
        let text = match self {
            Self::Apt { uri, suite, components, .. } => format!("Types: deb\nURIs: {uri}\nSuites: {suite}\nComponents: {}\nSigned-By: {keyring}\n", components.iter().format(" ")),
            Self::Dnf { base_url, .. } => format!("[{name}]\nname={name}\nbaseurl={base_url}\nenabled=1\ngpgcheck=1\nrepo_gpgcheck=1\ngpgkey=file://{keyring}\n"),
        };
        let is_current = digest(&source) == Some(&Sha256::digest(&text).0);
        Ok(replaced.into_iter().chain((!is_current).then(|| (source, Content::file(text, 0o644)))).collect())
    }

    async fn is_listed(&self, machine: &Machine) -> Result<bool, MachineError> {
        const TARGETS: [&str; 5] = ["apt-get", "indextargets", "--no-release-info", "--format", "$(REPO_URI) $(RELEASE)"];
        match self {
            Self::Apt { uri, suite, .. } => {
                let targets = String::from_utf8_lossy_owned(machine.exec(TARGETS).await?);
                Ok(targets.lines().filter_map(|line| line.split_once(' ')).any(|(listed, release)| listed.trim_end_matches('/') == uri.trim_end_matches('/') && release == suite))
            }
            Self::Dnf { .. } => Ok(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflicts {
    Refuse,
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Software<'name> {
    pub name: &'name str,
    pub packages: &'name [&'name str],
    pub conflicts: Conflicts = Conflicts::Refuse,
}

impl Software<'_> {
    pub async fn install(&self, machine: &Machine, repository: impl Fn(&Distribution) -> Option<Repository>, within: Duration) -> Result<(), MachineError> {
        machine.wait_for_package_manager(|| self.converge(machine, &repository), within).await
    }

    async fn converge(&self, machine: &Machine, repository: &impl Fn(&Distribution) -> Option<Repository>) -> Result<(), MachineError> {
        let Self { name, packages, conflicts } = *self;
        let installed = Installed::observe(machine).await?;
        let (Installed { distribution, manager, .. }, missing) = (&installed, installed.missing(packages));
        let Some(repository) = repository(distribution) else {
            return missing.is_empty().ok_or_else(|| machine.failed(format!("install {name} on {distribution}, for which it has no packages"), None));
        };
        let authorities: &[&str] = match missing.first() {
            Some(_) if *manager == PackageManager::Apt => &["ca-certificates"],
            Some(_) | None => &[],
        };
        machine.change_packages(manager.install(Conflicts::Refuse), &installed.missing(authorities)).await?;
        let files = repository.outdated(machine, name, !missing.is_empty()).await?;
        machine.root().configure(files, machine.change_packages(manager.install(conflicts), &missing)).await.map(drop)
    }

    pub async fn remove(&self, machine: &Machine, within: Duration) -> Result<(), MachineError> {
        machine.remove_packages(self.packages, within).await?;
        machine.root().place(iter::chain(apt_files(self.name), dnf_files(self.name)).map(|path| (path, Content::Absent))).await.map(drop)
    }
}

// --- [CHANGES]

#[derive(Clone, Copy)]
enum Change {
    Install,
    Remove,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn apt_files(name: &str) -> [String; 3] { [format!("/etc/apt/sources.list.d/{name}.sources"), format!("/etc/apt/keyrings/{name}.asc"), format!("/etc/apt/keyrings/{name}.gpg")] }

fn dnf_files(name: &str) -> [String; 3] { [format!("/etc/yum.repos.d/{name}.repo"), format!("/etc/pki/rpm-gpg/{name}.asc"), format!("/etc/pki/rpm-gpg/{name}.gpg")] }

impl Machine {
    pub async fn installed_packages(&self, packages: &[&str]) -> Result<BTreeSet<String>, MachineError> {
        match packages {
            [] => Ok(BTreeSet::new()),
            _ => Installed::observe(self).await.map(|installed| {
                let missing = installed.missing(packages);
                packages.iter().filter(|package| !missing.contains(package)).map(|package| (*package).to_owned()).collect()
            }),
        }
    }

    pub async fn package_versions(&self, packages: &[&str]) -> Result<BTreeMap<String, String>, MachineError> {
        let installed = Installed::observe(self).await?;
        let missing = installed.missing(packages);
        let offered = match missing.as_slice() {
            [] => Vec::new(),
            missing => self.root().exec(shell(installed.manager.offered()).args(missing)).await.map_err(|failure| match failure {
                locked if is_locked(&locked) => self.failed("refresh its package lists", Some(io::Error::new(ErrorKind::ResourceBusy, locked).into())),
                failure => failure,
            })?,
        };
        let offered = str::from_utf8(&offered).map_err(|source| self.malformed("versions of packages", Some(source.into())))?;
        let offered = offered.lines().filter_map(|line| line.split_once('\t')).map(|(name, version)| (name.to_owned(), version.to_owned()));
        let present = packages.iter().filter_map(|name| {
            let package = installed.packages.iter().find(|package| package.state == PackageState::Installed && package.is_named(name))?;
            Some(((*name).to_owned(), package.version.clone()))
        });
        Ok(offered.chain(present).collect())
    }

    pub async fn packages(&self) -> Result<BTreeSet<Package>, MachineError> { Installed::observe(self).await.map(|installed| installed.packages) }

    pub async fn ensure_program(&self, program: &str, package: &str, within: Duration) -> Result<(), MachineError> {
        const FIND: &str = r#"program=$(command -v -- "$1") && test "$(basename -- "$(readlink -f -- "$program")")" != busybox"#;
        let find = async || self.run(shell(FIND).args([program])).await;
        match find().await?.status {
            ExitStatus::Exited(0) => Ok(()),
            ExitStatus::Exited(_) | ExitStatus::Signalled(_) => {
                self.ensure_packages(&[package], within).await?;
                self.require_success(find().await?, || format!("find `{program}` of the package `{package}`")).map(drop)
            }
        }
    }

    pub async fn ensure_packages(&self, packages: &[&str], within: Duration) -> Result<(), MachineError> { self.wait_for_package_manager(|| self.converge(Change::Install, packages), within).await }

    pub async fn remove_packages(&self, packages: &[&str], within: Duration) -> Result<(), MachineError> { self.wait_for_package_manager(|| self.converge(Change::Remove, packages), within).await }

    async fn converge(&self, change: Change, packages: &[&str]) -> Result<(), MachineError> {
        if packages.is_empty() {
            return Ok(());
        }
        let installed = Installed::observe(self).await?;
        let (script, affected) = match change {
            Change::Install => (installed.manager.install(Conflicts::Refuse), installed.missing(packages)),
            Change::Remove => (installed.manager.remove(), installed.present(packages)),
        };
        self.change_packages(script, &affected).await
    }

    async fn change_packages(&self, script: &str, packages: &[&str]) -> Result<(), MachineError> {
        const CONFIGURED: &str = r#"
            export DEBIAN_FRONTEND=noninteractive
            test -z "$(ls /var/lib/dpkg/updates 2>/dev/null)" ||
                dpkg --force-confold --configure -a </dev/null ||
                apt-get install -y -qq --no-remove --fix-broken -o Dpkg::Options::=--force-confold </dev/null ||
                exit"#;
        if packages.is_empty() {
            return Ok(());
        }
        let output = self.root().run(detached(&[CONFIGURED, script].join("\n")).args(packages)).await?;
        self.require_success(output, || format!("change of the packages {}", packages.join(", "))).map(drop)
    }

    async fn wait_for_package_manager<Attempt: Future<Output = Result<(), MachineError>>>(&self, change: impl FnMut() -> Attempt, within: Duration) -> Result<(), MachineError> {
        poll(self.host().into_owned(), "a package change", within, change, is_locked).await
    }
}

fn is_locked(failure: &MachineError) -> bool {
    const LOCKED: [&str; 6] =
        ["E: Could not get lock ", "locked by another process", " already locked by ", "Failed to obtain rpm transaction lock", "nable to lock database", "System management is locked by "];
    matches!(failure, MachineError::Command { source, .. } if LOCKED.iter().any(|message| source.diagnostic.contains(message)))
}
