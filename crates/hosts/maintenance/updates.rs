use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use futures::future::{join, join_all};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize};
use zirbana_machine::facts::Distribution;
use zirbana_machine::{Machine, MachineError, files::Content};
use zirbana_service_manager::units::{TransientService, UnitName, UnitType, Units};
use zirbana_service_manager::{ActiveState, Execution, ServiceError};

use crate::errors::MaintenanceError;
use crate::system::{PENDING, RUNS_REPLACED_CODE};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const UNIT: &str = "security-updates";

const PREFERENCES: &str = "/run/security-updates.preferences";

const LOCK: &str = "/run/security-updates.lock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Updates {
    pub packages: BTreeSet<String>,
    pub services: BTreeSet<String>,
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

    async fn preferences(&self, machine: &Machine) -> Result<Option<Content>, MachineError> {
        let Self::Archive { releases } = self else { return Ok(None) };
        let own = machine.root().read(Path::new("/etc/apt/preferences")).await?.unwrap_or_default();
        let pins = releases.iter().map(|release| (release.as_str(), 990)).chain([("*", -1)]);
        let pins = pins.map(|(release, priority)| format!("Package: *\nPin: release {release}\nPin-Priority: {priority}\n\n").into_bytes());
        Ok(Some(Content::file(pins.chain([own]).collect::<Vec<_>>().concat(), 0o644)))
    }

    async fn held(&self, machine: &Machine) -> Result<BTreeSet<String>, MachineError> {
        match self {
            Self::Archive { .. } => Ok(String::from_utf8_lossy(&machine.exec(["apt-mark", "showhold"]).await?).lines().map(str::to_owned).collect()),
            Self::Repositories { .. } => Ok(BTreeSet::new()),
        }
    }

    fn commands(&self, packages: &[&str]) -> NEVec<NEVec<String>> {
        let named = |upgrade: &str| packages.first().map(|_| command(&format!("{upgrade} {}", packages.join(" "))));
        match self {
            Self::Archive { .. } => {
                const APT: &str = "apt-get -y -o DPkg::Lock::Timeout=300 -o Dpkg::Options::=--force-confold";
                let kernels = r"apt-get --simulate autoremove | sed -n 's/^Remv \(linux-\(headers\|image\|modules\)-[^ ]*\).*/\1/p' | xargs -r";
                let repair = format!("dpkg --force-confold --configure -a || exec {APT} --no-remove --fix-broken install");
                let upgrades = [
                    script(&repair),
                    script(&format!("{kernels} {APT} remove --")),
                    command(&format!("{APT} -o Dir::Etc::Preferences={PREFERENCES} -o APT::Default-Release= --no-remove --with-new-pkgs upgrade")),
                ];
                let named = named(&format!("{APT} --no-remove --only-upgrade install --"));
                NEVec::from((command("apt-get -o APT::Update::Error-Mode=any update"), upgrades.into_iter().chain(named).collect()))
            }
            Self::Repositories { plugin, selection } => {
                let repair = script("dnf -q repoquery --installed --duplicates --latest-limit=-1 | xargs -r dnf -y remove");
                let upgrade = command(&format!("dnf -y upgrade {selection}"));
                let pending = script(&format!(r"dnf needs-restarting -r | sed -n 's/^  \* //p' >{PENDING}"));
                NEVec::from((command(&format!("dnf -y --refresh install {plugin}")), [repair, upgrade].into_iter().chain(named("dnf -y upgrade")).chain([pending]).collect()))
            }
        }
    }

    fn after(&self) -> BTreeSet<UnitName> {
        match self {
            Self::Archive { .. } => ["apt-daily", "apt-daily-upgrade"].map(|name| UnitName::new(name, UnitType::Service)).into(),
            Self::Repositories { .. } => BTreeSet::new(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn supports(distribution: &Distribution) -> bool { Source::of(distribution).is_some() }

fn command(line: &str) -> NEVec<String> {
    let mut words = line.split_ascii_whitespace().map(str::to_owned);
    NEVec::from((words.next().unwrap_or_default(), words.collect()))
}

fn script(text: &str) -> NEVec<String> { NEVec::from(("sh".to_owned(), ["-c", text, "sh"].map(str::to_owned).into())) }

impl Updates {
    pub(crate) async fn start(&self, machine: &Machine, units: &Units<'_>, within: Duration) -> Result<(), MaintenanceError> {
        let unit = UnitName::new(UNIT, UnitType::Service);
        let starting = async {
            match units.execution(&unit).await? {
                Some(Execution { is_running: true, .. }) => return Ok(()),
                Some(_) => units.unload(&unit).await?,
                None => (),
            }
            let distribution = Distribution::observe(machine).await?;
            let source = Source::of(&distribution).ok_or_else(|| MaintenanceError::Unsupported { host: machine.host().into_owned(), distribution: distribution.name })?;
            machine.root().place(source.preferences(machine).await?.map(|preferences| (PREFERENCES, preferences))).await?;
            Ok(units.run(&self.service(&source, machine, units, within).await?).await?)
        };
        machine.root().while_locked(Path::new(LOCK), starting, MaintenanceError::from).await
    }

    async fn service(&self, source: &Source, machine: &Machine, units: &Units<'_>, within: Duration) -> Result<TransientService, MaintenanceError> {
        const RESUME: &str = r#"
            test "$EXIT_CODE$EXIT_STATUS" != exited0 || exit 0
            failed=0
            for service do
                if runs_replaced_code "$service"; then systemctl restart -- "$service"; else systemctl start -- "$service"; fi || failed=1
            done
            exit "$failed""#;
        let (installed, held) = join(machine.packages(), source.held(machine)).await;
        let (installed, held) = (installed?, held?);
        let is_upgradable = |name: &&String| !held.contains(*name) && installed.iter().any(|package| package.name == **name);
        let packages = self.packages.iter().filter(is_upgradable).map(String::as_str).collect::<Vec<_>>();
        let states = self.services.iter().map(async |service| {
            let unit = UnitName::new(service, UnitType::Service);
            let status = units.status(&unit).await?;
            Ok::<_, ServiceError>((status.is_active() || status.active == Some(ActiveState::Failed)).then(|| unit.to_string()))
        });
        let services = join_all(states).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        let resume = services.first().map(|_| script(&[RUNS_REPLACED_CODE, RESUME].join("\n")).into_nonempty_iter().chain(services.iter().cloned()).collect::<NEVec<_>>());
        Ok(TransientService {
            name: UNIT.to_owned(),
            exec_start: source.commands(&packages),
            exec_start_post: resume.iter().cloned().collect(),
            exec_stop_post: resume.into_iter().collect(),
            timeout_start: Some(within),
            environment: BTreeMap::from([("DEBIAN_FRONTEND", "noninteractive"), ("LC_ALL", "C")].map(|(variable, value)| (variable.to_owned(), value.to_owned()))),
            after: source.after(),
        })
    }
}
