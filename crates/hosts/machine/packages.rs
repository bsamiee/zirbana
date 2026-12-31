use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::path::Path;

use itertools::Itertools;
use sha2::{Digest, Sha256};
use strum::VariantArray;
use zirbana_filesystem::Download;
use zirbana_terminal::process::ExitStatus;

use crate::commands::{detached, shell};
use crate::errors::MachineError;
use crate::facts::Distribution;
use crate::files::Content;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANAGERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum PackageManager {
    Apt,
    Dnf,
    Apk,
    Pacman,
    Zypper,
}

struct Scripts {
    families: &'static [&'static str],
    list: &'static str,
    offered: &'static str,
    change: &'static str,
}

impl PackageManager {
    const fn scripts(self) -> Scripts {
        const APK: &str = r#"
            case $# in 0) set -- --installed;; *) apk update >&2 || exit; set -- --available -- "$@";; esac
            printed=$(apk list "$@") || exit
            printf '%s\n' "$printed" | sed -nE 's/^(.*)-([^-]*-r[0-9]+) ([^ ]+) .*/Name: \1\nVersion: \2\nArchitecture: \3\n/p'"#;
        const RPM: &str = r"exec rpm --query --all --queryformat='Name: %{NAME}\nVersion: %{EVR}\nArchitecture: %{ARCH}\n\n'";
        match self {
            Self::Apt => Scripts {
                families: &["debian", "ubuntu"],
                list: r"exec dpkg-query --show --showformat='Name: ${Package}\nVersion: ${Version}\nArchitecture: ${Architecture}\nState: ${db:Status-Want} ${db:Status-Status}\n\n'",
                offered: r#"
                    find() { found=$(apt-cache show --no-all-versions -- "$@" 2>/dev/null); test "$(printf '%s\n' "$found" | grep -c '^Package: ')" -ge "$#"; }
                    find "$@" || { flock --verbose --timeout 300 /var/lib apt-get update -qq >&2; updated=$?; find "$@" || test "$updated" -eq 0 || exit "$updated"; }
                    printf '%s\n' "$found""#,
                change: r#"test "$verb" = remove || apt-get update -qq || :; exec apt-get "$verb" -y -qq ${refuse:+--no-remove} -o Dpkg::Options::=--force-confold -- "$@""#,
            },
            Self::Dnf => Scripts {
                families: &["fedora", "rhel"],
                list: RPM,
                offered: r#"exec dnf --quiet repoquery --latest-limit=1 --queryformat='Name: %{name}\nVersion: %{evr}\nArchitecture: %{arch}\n\n' "$@""#,
                change: r#"exec dnf --setopt=exit_on_lock=True "$verb" -y -q ${remove:+--allowerasing} "$@""#,
            },
            Self::Apk => Scripts { families: &["alpine"], list: APK, offered: APK, change: r#"test "$verb" = remove || exec apk add --no-cache -- "$@"; exec apk del -- "$@""# },
            Self::Pacman => Scripts {
                families: &["arch"],
                list: "exec pacman --query --info",
                offered: r#"
                    pacman --sync --refresh >&2 || exit
                    pacman --sync --info -- "$@" 2>/dev/null || :"#,
                change: r#"test "$verb" = remove || exec pacman --noconfirm --needed --sync -- "$@"; exec pacman --noconfirm --remove -- "$@""#,
            },
            Self::Zypper => Scripts { families: &["suse"], list: RPM, offered: r#"zypper --non-interactive --quiet info -- "$@" || test "$?" -eq 104"#, change: r#"exec zypper -n "$verb" -- "$@""# },
        }
    }
}

impl Distribution {
    pub fn package_manager(&self) -> Option<PackageManager> { PackageManager::VARIANTS.iter().copied().find(|manager| manager.scripts().families.iter().any(|family| self.is_like(family))) }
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

    pub fn is_installed_as(&self, specification: &str) -> bool { self.state == PackageState::Installed && self.is_named(specification) }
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
        let packages = listed(&machine.text(shell(manager.scripts().list)).await?).collect();
        Ok(Self { distribution, manager, packages })
    }

    fn missing<'name>(&self, packages: &[&'name str]) -> Vec<&'name str> { packages.iter().copied().filter(|name| !self.packages.iter().any(|package| package.is_installed_as(name))).collect() }
}

// --- [REPOSITORIES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repository {
    Apt { uri: String, suite: String, components: Vec<String>, key: Download<'static> },
    Dnf { base_url: String, key: Download<'static> },
}

impl Repository {
    async fn outdated(&self, machine: &Machine, name: &str, missing: &[&str]) -> Result<Vec<(String, Content)>, MachineError> {
        const ARMOR: &[u8] = b"-----BEGIN PGP PUBLIC KEY BLOCK-----";
        let ([source, armored, binary], key) = match self {
            Self::Apt { key, .. } => (apt_files(name), key),
            Self::Dnf { key, .. } => (dnf_files(name), key),
        };
        let digests = machine.root().contents::<[u8; 32]>([&source, &armored, &binary]).await?;
        let digest = |path: &str| digests.get(Path::new(path));
        if digest(&source).is_none() && (missing.is_empty() || self.is_listed(machine).await?) {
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
            Self::Apt { uri, suite, .. } =>
                Ok(machine.text(TARGETS).await?.lines().filter_map(|line| line.split_once(' ')).any(|(listed, release)| listed.trim_end_matches('/') == uri.trim_end_matches('/') && release == suite)),
            Self::Dnf { .. } => Ok(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum Conflicts {
    Refuse,
    Remove,
}

#[derive(Clone, Copy, derive_more::Display)]
enum Change {
    #[display("verb=install {_0}=1")]
    Install(Conflicts),
    #[display("verb=remove")]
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
        let (Self { name, packages, conflicts }, repository) = (*self, &repository);
        let installing = async |installed: Installed| {
            let (Installed { distribution, manager, .. }, missing) = (&installed, installed.missing(packages));
            let Some(repository) = repository(distribution) else {
                return missing.is_empty().ok_or_else(|| machine.failed(format!("install {name} on {distribution}, for which it has no packages"), None));
            };
            let authorities = missing.first().map(|_| "ca-certificates");
            machine.change_packages(*manager, Change::Install(Conflicts::Refuse), &installed.missing(authorities.as_slice())).await?;
            let files = repository.outdated(machine, name, &missing).await?;
            machine.root().configure(files, machine.change_packages(*manager, Change::Install(conflicts), &missing)).await.map(drop)
        };
        machine.converge_packages(installing, within).await
    }

    pub async fn remove(&self, machine: &Machine, within: Duration) -> Result<(), MachineError> {
        machine.remove_packages(self.packages, within).await?;
        machine.root().place(iter::chain(apt_files(self.name), dnf_files(self.name)).map(|path| (path, Content::Absent))).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listed(printed: &str) -> impl Iterator<Item = Package> {
    printed.split("\n\n").filter_map(|paragraph| {
        let fields = paragraph.lines().rev().filter_map(|line| line.split_once(':')).map(|(field, value)| (field.trim(), value.trim())).collect::<BTreeMap<_, _>>();
        let field = |names: &[&str]| names.iter().find_map(|name| fields.get(name)).map(|value| (*value).to_owned());
        let state = match fields.get("State").and_then(|state| state.split_once(' ')) {
            Some((_, "not-installed" | "config-files")) => return None,
            None | Some((_, "installed")) => PackageState::Installed,
            Some(("deinstall" | "purge", _)) => PackageState::Leaving,
            Some(_) => PackageState::Unconfigured,
        };
        Some(Package { name: field(&["Name", "Package"])?, architecture: field(&["Architecture", "Arch"])?, version: field(&["Version"])?, state })
    })
}

fn apt_files(name: &str) -> [String; 3] { [format!("/etc/apt/sources.list.d/{name}.sources"), format!("/etc/apt/keyrings/{name}.asc"), format!("/etc/apt/keyrings/{name}.gpg")] }

fn dnf_files(name: &str) -> [String; 3] { [format!("/etc/yum.repos.d/{name}.repo"), format!("/etc/pki/rpm-gpg/{name}.asc"), format!("/etc/pki/rpm-gpg/{name}.gpg")] }

impl Machine {
    pub async fn package_versions(&self, packages: &[&str]) -> Result<BTreeMap<String, String>, MachineError> {
        let installed = Installed::observe(self).await?;
        let offered = match installed.missing(packages).as_slice() {
            [] => String::new(),
            missing => self.root().text(shell(installed.manager.scripts().offered).args(missing)).await.map_err(|failure| match failure {
                locked if is_locked(&locked) => self.failed("refresh its package lists", Some(io::Error::new(ErrorKind::ResourceBusy, locked).into())),
                failure => failure,
            })?,
        };
        let offered = listed(&offered).collect::<Vec<_>>();
        let version = |name: &str| {
            let present = installed.packages.iter().find(|package| package.is_installed_as(name));
            present.or_else(|| offered.iter().find(|package| package.is_named(name))).map(|package| package.version.clone())
        };
        Ok(packages.iter().filter_map(|name| Some(((*name).to_owned(), version(name)?))).collect())
    }

    pub async fn packages(&self) -> Result<BTreeSet<Package>, MachineError> { Installed::observe(self).await.map(|installed| installed.packages) }

    pub async fn ensure_program(&self, program: &str, package: &str, within: Duration) -> Result<(), MachineError> {
        const FIND: &str = r#"program=$(command -v -- "$1") && test "$(basename -- "$(readlink -f -- "$program")")" != busybox"#;
        let find = async || self.run(shell(FIND).args([program])).await;
        if find().await?.status != ExitStatus::Exited(0) {
            self.ensure_packages(&[package], within).await?;
            self.require_success(find().await?, format_args!("find `{program}` of the package `{package}`"))?;
        }
        Ok(())
    }

    pub async fn ensure_packages(&self, packages: &[&str], within: Duration) -> Result<(), MachineError> {
        let installing = async |installed: Installed| self.change_packages(installed.manager, Change::Install(Conflicts::Refuse), &installed.missing(packages)).await;
        if packages.is_empty() { Ok(()) } else { self.converge_packages(installing, within).await }
    }

    pub async fn remove_packages(&self, packages: &[&str], within: Duration) -> Result<(), MachineError> {
        let removing = async |installed: Installed| {
            let present = packages.iter().copied().filter(|name| installed.packages.iter().any(|package| package.is_named(name))).collect::<Vec<_>>();
            self.change_packages(installed.manager, Change::Remove, &present).await
        };
        self.converge_packages(removing, within).await
    }

    async fn change_packages(&self, manager: PackageManager, change: Change, packages: &[&str]) -> Result<(), MachineError> {
        const ALONE: &str = r#"
            exec 9</var/lib || exit
            flock -n 9 || { echo "its packages are already locked by another change" >&2; exit 75; }"#;
        const CONFIGURED: &str = r#"
            export DEBIAN_FRONTEND=noninteractive
            test -z "$(ls /var/lib/dpkg/updates 2>/dev/null)" ||
                dpkg --force-confold --configure -a </dev/null ||
                apt-get install -y -qq --no-remove --fix-broken -o Dpkg::Options::=--force-confold </dev/null ||
                exit"#;
        if packages.is_empty() {
            return Ok(());
        }
        let output = self.root().run(detached(&[ALONE, "(", CONFIGURED, &change.to_string(), manager.scripts().change, ") 9<&-"].join("\n")).args(packages)).await?;
        self.require_success(output, format_args!("change of the packages {}", packages.join(", "))).map(drop)
    }

    async fn converge_packages<Changing: Future<Output = Result<(), MachineError>>>(&self, change: impl Fn(Installed) -> Changing, within: Duration) -> Result<(), MachineError> {
        self.poll("a package change", within, async || change(Installed::observe(self).await?).await, is_locked).await
    }
}

fn is_locked(failure: &MachineError) -> bool {
    const LOCKED: [&str; 7] = [
        "E: Could not get lock ",
        "locked by another process",
        " already locked by ",
        "timeout while waiting to get lock",
        "Failed to obtain rpm transaction lock",
        "nable to lock database",
        "System management is locked by ",
    ];
    matches!(failure, MachineError::Command { source, .. } if LOCKED.iter().any(|message| source.diagnostic.contains(message)))
}
