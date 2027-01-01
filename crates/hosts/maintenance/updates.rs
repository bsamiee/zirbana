use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_machine::facts::Distribution;
use zirbana_machine::{Machine, MachineError, files::Content};
use zirbana_service_manager::units::{Exec, Limit, ServiceType, ServiceUnit, Unit, UnitName, UnitOptions, UnitType, Units};
use zirbana_service_manager::{ActiveState, Execution, ServiceError};

use crate::system::{PENDING, RUNS_REPLACED_CODE};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const UNIT: &str = "security-updates";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Updates {
    pub packages: BTreeSet<String>,
    pub services: BTreeSet<String>,
    pub retries_kernel: bool,
}

impl Updates {
    pub(crate) async fn start(&self, machine: &Machine, units: &Units, within: Duration) -> Result<(), ServiceError> {
        const LOCK: &str = "/run/security-updates.lock";
        const RESUME: &str = r#"
            test "$EXIT_CODE$EXIT_STATUS" != exited0 || exit 0
            failed=0
            for service do
                if runs_replaced_code "$service"; then systemctl restart -- "$service"; else systemctl start -- "$service"; fi || failed=1
            done
            exit "$failed""#;
        let unit = UnitName::new(UNIT, UnitType::Service);
        let starting = async {
            if let Some(Execution { is_running: true, .. }) = units.execution(&unit).await? {
                return Ok(());
            }
            let distribution = Distribution::observe(machine).await?;
            let unsupported = || machine.failed(format!("find the security updates of {}", distribution.name), Some(io::Error::from(ErrorKind::Unsupported).into()));
            let (exec_start, after) = Source::of(&distribution).ok_or_else(unsupported)?.prepare(machine, &self.packages).await?;
            let states = self.services.iter().map(async |service| {
                let unit = UnitName::new(service, UnitType::Service);
                let status = units.status(&unit).await?;
                Ok::<_, ServiceError>((status.is_active() || status.active == Some(ActiveState::Failed)).then(|| unit.to_string()))
            });
            let services = join_all(states).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
            let resume = NEVec::try_from_vec(services).map(|services| Exec::from(script(&[RUNS_REPLACED_CODE, RESUME].join("\n"), services)));
            let program = ServiceUnit {
                name: UNIT.to_owned(),
                r#type: ServiceType::Oneshot,
                exec_start: exec_start.into_iter().map(Exec::from).collect(),
                exec_start_post: resume.iter().cloned().collect(),
                exec_stop_post: resume.into_iter().collect(),
                remain_after_exit: Some(true),
                timeout_start: Some(Limit::At(within)),
                environment: BTreeMap::from([("DEBIAN_FRONTEND", "noninteractive"), ("LC_ALL", "C")].map(|(variable, value)| (variable.to_owned(), value.to_owned()))),
                ..
            };
            units.install(&[Unit { definition: program.into(), options: UnitOptions { after, .. }, .. }]).await?;
            units.begin_restart(&unit).await
        };
        machine.root().while_locked(LOCK, starting).await?
    }
}

enum Source {
    Archive { releases: Vec<String> },
    Repositories { plugin: &'static str, selection: &'static str },
}

impl Source {
    fn of(distribution: &Distribution) -> Option<Self> {
        match (distribution.id.as_str(), &distribution.codename) {
            ("debian", Some(codename)) => Some(Self::Archive { releases: vec![format!("o=Debian,n={codename}-security,l=Debian-Security")] }),
            ("ubuntu", Some(codename)) => {
                let releases = [("Ubuntu", "security"), ("UbuntuESM", "infra-security"), ("UbuntuESMApps", "apps-security")];
                Some(Self::Archive { releases: releases.map(|(origin, suite)| format!("o={origin},a={codename}-{suite},l={origin}")).into() })
            }

            ("almalinux" | "ol" | "rhel" | "rocky", _) => Some(Self::Repositories { plugin: "dnf-plugins-core", selection: "--security" }),
            ("fedora", _) => Some(Self::Repositories { plugin: "dnf5-plugins", selection: "--security" }),
            ("centos", _) => Some(Self::Repositories { plugin: "dnf-plugins-core", selection: "" }),

            _ => None,
        }
    }

    async fn prepare(self, machine: &Machine, packages: &BTreeSet<String>) -> Result<(NEVec<NEVec<String>>, BTreeSet<UnitName>), MachineError> {
        let installed = machine.packages().await?;
        let upgrading = |held: &str, upgrade: &str| {
            let is_upgradable = |name: &&String| !held.lines().contains(&name.as_str()) && installed.iter().any(|package| package.name == **name);
            let mut names = packages.iter().filter(is_upgradable).peekable();
            names.peek().is_some().then(|| command(&format!("{upgrade} {}", names.format(" "))))
        };
        match self {
            Self::Archive { releases } => {
                const APT: &str = "apt-get -y -o DPkg::Lock::Timeout=300 -o Dpkg::Options::=--force-confold";
                const PREFERENCES: &str = "/run/security-updates.preferences";
                let (root, held) = (machine.root(), machine.text(["apt-mark", "showhold"]).await?);
                let own = root.read("/etc/apt/preferences").await?.unwrap_or_default();
                let pins = releases.iter().map(|release| (release.as_str(), 990)).chain([("*", -1)]);
                let pins = pins.map(|(release, priority)| format!("Package: *\nPin: release {release}\nPin-Priority: {priority}\n\n").into_bytes());
                root.place([(PREFERENCES, Content::file(pins.chain([own]).collect::<Vec<_>>().concat(), 0o644))]).await?;
                let kernels = r"apt-get --simulate autoremove | sed -n 's/^Remv \(linux-\(headers\|image\|modules\)-[^ ]*\).*/\1/p' | xargs -r";
                let upgrades = [
                    script(&format!("dpkg --force-confold --configure -a || exec {APT} --no-remove --fix-broken install"), []),
                    script(&format!("{kernels} {APT} remove --"), []),
                    command(&format!("{APT} -o Dir::Etc::Preferences={PREFERENCES} -o APT::Default-Release= --no-remove --with-new-pkgs upgrade")),
                ];
                let named = upgrading(&held, &format!("{APT} --no-remove --only-upgrade install --"));
                let commands = NEVec::from((command("apt-get -o APT::Update::Error-Mode=any update"), upgrades.into_iter().chain(named).collect()));
                Ok((commands, ["apt-daily", "apt-daily-upgrade"].map(|name| UnitName::new(name, UnitType::Service)).into()))
            }
            Self::Repositories { plugin, selection } => {
                let repair = script("dnf -q repoquery --installed --duplicates --latest-limit=-1 | xargs -r dnf -y remove", []);
                let upgrade = command(&format!("dnf -y upgrade {selection}"));
                let pending = script(&format!(r"dnf needs-restarting -r | sed -n 's/^  \* //p' >{PENDING}"), []);
                let upgrades = [repair, upgrade].into_iter().chain(upgrading("", "dnf -y upgrade")).chain([pending]);
                Ok((NEVec::from((command(&format!("dnf -y --refresh install {plugin}")), upgrades.collect())), BTreeSet::new()))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn supports(distribution: &Distribution) -> bool { Source::of(distribution).is_some() }

fn command(line: &str) -> NEVec<String> {
    let mut words = line.split_ascii_whitespace().map(str::to_owned);
    NEVec::from((words.next().unwrap_or_default(), words.collect()))
}

fn script(text: &str, subjects: impl IntoIterator<Item = String>) -> NEVec<String> { NEVec::from(("sh".to_owned(), ["-c", text, "sh"].map(str::to_owned).into_iter().chain(subjects).collect())) }
