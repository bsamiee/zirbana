use core::{iter, time::Duration};
use std::collections::BTreeSet;
use std::error::Report;
use std::ffi::OsStr;

use backon::{ExponentialBuilder, Retryable};
use itertools::{Either, Itertools};
use strum::VariantNames;
use tokio::time::timeout;
use zirbana_terminal::process::ExitStatus;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, strum::EnumString, VariantNames)]
#[strum(serialize_all = "kebab-case")]
enum PackageManager {
    AptGet,
    Dnf,
    Apk,
    Zypper,
    Pacman,
}

struct Commands {
    list: &'static [&'static str],
    install: &'static [&'static str],
    remove: &'static [&'static str],
}

impl PackageManager {
    const fn commands(self) -> Commands {
        match self {
            Self::AptGet => Commands {
                list: &["dpkg-query", "--show", r"--showformat=${db:Status-Status}\t${Package}\n"],
                install: &["sh", "-c", r#"apt-get update -qq || :; exec apt-get --no-remove install -y -qq -- "$@""#, "sh"],
                remove: &["apt-get", "remove", "-y", "-qq", "--"],
            },
            Self::Dnf => Commands {
                list: &["rpm", "--query", "--all", r"--queryformat=%{NAME}\n%{NAME}.%{ARCH}\n"],
                install: &["dnf", "--setopt=exit_on_lock=True", "install", "-y", "-q", "--"],
                remove: &["dnf", "--setopt=exit_on_lock=True", "remove", "-y", "-q", "--"],
            },
            Self::Apk => Commands { list: &["apk", "info"], install: &["apk", "add", "--no-cache", "--"], remove: &["apk", "del", "--"] },
            Self::Zypper => Commands {
                list: &["rpm", "--query", "--all", r"--queryformat=%{NAME}\n%{NAME}.%{ARCH}\n"],
                install: &["zypper", "--non-interactive", "install", "--"],
                remove: &["zypper", "--non-interactive", "remove", "--"],
            },
            Self::Pacman => Commands { list: &["pacman", "--query", "--quiet"], install: &["pacman", "--noconfirm", "--needed", "--sync", "--"], remove: &["pacman", "--noconfirm", "--remove", "--"] },
        }
    }
}

pub(crate) struct Packages {
    commands: Commands,
    installed: BTreeSet<String>,
    incomplete: BTreeSet<String>,
}

impl Packages {
    pub(crate) async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        const FIND: &str = r#"for program do command -v -- "$program" >/dev/null || continue; printf %s "$program"; break; done"#;
        let program = machine.exec(shell(FIND, PackageManager::VARIANTS), &[], Privilege::Root).await?;
        let manager = str::from_utf8(&program).ok().and_then(|program| program.parse::<PackageManager>().ok());
        let commands = manager.ok_or_else(|| machine.failed(format!("manage packages without one of {}", PackageManager::VARIANTS.iter().format(", ")), None))?.commands();
        let packages = machine.exec(shell(r#"exec "$@""#, commands.list), &[], Privilege::Root).await?;
        let packages = str::from_utf8(&packages).map_err(|source| machine.malformed("list of packages", Some(source.into())))?;
        let present = packages.lines().map(|line| line.split_once('\t').unwrap_or(("installed", line))).filter(|(state, _)| !matches!(*state, "not-installed" | "config-files"));
        let (installed, incomplete) = present.partition_map(|(state, package)| match state {
            "installed" => Either::Left(package.to_owned()),
            _ => Either::Right(package.to_owned()),
        });
        Ok(Self { commands, installed, incomplete })
    }

    pub(crate) fn present<'name>(&self, packages: impl IntoIterator<Item = &'name str>) -> impl Iterator<Item = &'name str> {
        packages.into_iter().filter(|package| self.installed.contains(*package) || self.incomplete.contains(*package))
    }

    fn missing<'name>(&self, packages: &[&'name str]) -> impl Iterator<Item = &'name str> { packages.iter().copied().filter(|package| !self.installed.contains(*package)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub async fn ensure_program(&self, program: &str, package: &str, within: Duration) -> Result<(), MachineError> {
        const FIND: &str = r#"program=$(command -v -- "$1") && test "$(basename -- "$(readlink -f -- "$program")")" != busybox"#;
        let find = async || self.run(shell(FIND, [program]), &[], Privilege::User).await;
        match find().await?.status {
            ExitStatus::Exited(0) => Ok(()),
            ExitStatus::Exited(_) | ExitStatus::Signalled(_) => {
                self.ensure_packages(&[package], within).await?;
                self.require_success(find().await?, || format!("find `{program}` of the package `{package}`")).map(drop)
            }
        }
    }

    pub async fn installed_packages(&self, packages: &[&str]) -> Result<BTreeSet<String>, MachineError> {
        match packages {
            [] => Ok(BTreeSet::new()),
            packages => Packages::observe(self).await.map(|observed| packages.iter().filter_map(|package| observed.installed.get(*package).cloned()).collect()),
        }
    }

    pub async fn ensure_packages(&self, packages: &[&str], within: Duration) -> Result<(), MachineError> {
        let install = async || {
            let observed = Packages::observe(self).await?;
            self.change_packages(observed.commands.install, observed.missing(packages)).await
        };
        match packages {
            [] => Ok(()),
            _ => self.wait_for_package_manager(install, within).await,
        }
    }

    pub(crate) async fn remove_packages(&self, packages: &[&str], within: Duration) -> Result<(), MachineError> {
        let remove = async || {
            let observed = Packages::observe(self).await?;
            self.change_packages(observed.commands.remove, observed.present(packages.iter().copied())).await
        };
        self.wait_for_package_manager(remove, within).await
    }

    async fn change_packages<'name>(&self, command: &[&'name str], packages: impl Iterator<Item = &'name str>) -> Result<(), MachineError> {
        match packages.collect::<Vec<_>>().as_slice() {
            [] => Ok(()),
            packages => self.run_package_command(iter::chain(command, packages), &[]).await,
        }
    }

    pub(crate) async fn run_package_command(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8]) -> Result<(), MachineError> {
        const CHANGE: &str = r#"
            export DEBIAN_FRONTEND=noninteractive
            test -z "$(ls /var/lib/dpkg/updates 2>/dev/null)" || dpkg --configure -a </dev/null || exit
            exec "$@""#;
        self.exec(shell(CHANGE, command), input, Privilege::Root).await.map(drop)
    }

    pub(crate) async fn wait_for_package_manager(&self, change: impl AsyncFn() -> Result<(), MachineError>, within: Duration) -> Result<(), MachineError> {
        let mut lock = None;
        let pauses = ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(10)).without_max_times();
        let changing = (|| change()).retry(pauses).when(is_locked).notify(|failure, _| lock = Some(Report::new(failure).to_string()));
        let changed = timeout(within, changing).await;
        let expired = |_| MachineError::Timeout { host: self.host().into_owned(), operation: iter::chain(["a package change".to_owned()], lock).join(" after ") };
        changed.map_err(expired).flatten()
    }
}

fn is_locked(failure: &MachineError) -> bool {
    const LOCKED: [&str; 6] =
        ["E: Could not get lock ", "locked by another process", " already locked by ", "Failed to obtain rpm transaction lock", "nable to lock database", "System management is locked by "];
    matches!(failure, MachineError::Command { source, .. } if LOCKED.iter().any(|message| source.diagnostic.contains(message)))
}
