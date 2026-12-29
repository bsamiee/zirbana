use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::commands::{Privilege, shell};
use crate::files::assignments;
use crate::units::SHOW;
use crate::{Machine, MachineError};

// --- [MODULES] -------------------------------------------------------------------------

mod attempt;

// --- [VALUES] --------------------------------------------------------------------------

const RELEASE: &str = "/etc/os-release";
const MACHINE_ID: &str = "/etc/machine-id";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOST]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Boot {
    pub host: Uuid,
    pub id: Uuid,
}

impl Boot {
    fn read(machine: &Machine, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<Self, MachineError> {
        let id = |path: &str| {
            let text = files.get(Path::new(path)).ok_or_else(|| machine.malformed(format!("ID in `{path}`"), None))?;
            Uuid::try_parse_ascii(text.trim_ascii()).map_err(|source| machine.malformed(format!("ID in `{path}`"), Some(source.into())))
        };
        Ok(Self { host: id(MACHINE_ID)?, id: id(BOOT_ID)? })
    }

    fn since(self, former: Self) -> Continuity {
        match (self.host == former.host, self.id == former.id) {
            (true, true) => Continuity::Unchanged,
            (true, false) => Continuity::Rebooted,
            (false, _) => Continuity::Replaced,
        }
    }
}

#[derive(Clone, Copy)]
enum Continuity {
    Unchanged,
    Rebooted,
    Replaced,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    pub boot: Boot,
    pub kernel: String,
    pub kernel_packages: String,
    pub default_kernel: Option<String>,
    pub reboot_required: bool,
    pub is_stopping: bool,
}

impl System {
    pub async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        const KERNEL: &str = "/proc/sys/kernel/osrelease";
        const REBOOT: &str = "/run/reboot-required";
        const STATE: &str = r"show --property=SystemState --value && printf '\0'";
        let files = machine.read_all([RELEASE, KERNEL, MACHINE_ID, BOOT_ID, REBOOT].map(Path::new), Privilege::Root).await?;
        let query = match Release::read(machine, files.get(Path::new(RELEASE)).map_or_default(Vec::as_slice))? {
            Release::Apt { .. } =>
                r#"
                readlink /vmlinuz || readlink /boot/vmlinuz || :
                printf '\0'
                dpkg-query --show --showformat='${db:Status-Status}\t${binary:Package}\t${Version}\n' 'linux-image-*' || test "$?" = 1"#,
            Release::Dnf =>
                r"
                grubby --default-kernel 2>/dev/null || :
                printf '\0'
                rpm --query --all --queryformat='installed\t%{NAME}\t%{VERSION}-%{RELEASE}.%{ARCH}\n' 'kernel*-core'",
        };
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).map_err(|source| machine.malformed("installed kernels", Some(source.into())));
        let reply = text(machine.exec(shell(&[SHOW, STATE, query].join("\n"), [""; 0]), &[], Privilege::Root).await?)?;
        let [state, image, packages] = reply.split('\0').collect_array().ok_or_else(|| machine.malformed("installed kernels", None))?;
        let kernel = text(files.get(Path::new(KERNEL)).map_or_default(|name| name.trim_ascii().to_owned()))?;
        let default_kernel = Path::new(image.trim_ascii()).file_name().and_then(OsStr::to_str).and_then(|name| name.strip_prefix("vmlinuz-")).map(str::to_owned);
        let kernel_packages = packages.lines().filter_map(|line| line.strip_prefix("installed\t")).sorted().join("\n");
        let reboot_required = files.contains_key(Path::new(REBOOT)) || default_kernel.as_ref().is_some_and(|selected| *selected != kernel);
        Ok(Self { boot: Boot::read(machine, &files)?, kernel, kernel_packages, default_kernel, reboot_required, is_stopping: state.trim_ascii() == "stopping" })
    }

    fn missed_kernel(&self) -> Option<&String> { self.default_kernel.as_ref().filter(|selected| **selected != self.kernel) }
}

#[derive(Debug, Clone, Copy, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
enum Family {
    Debian,
    Ubuntu,
    #[strum(serialize = "almalinux", serialize = "centos", serialize = "fedora", serialize = "ol", serialize = "rhel", serialize = "rocky")]
    Fedora,
}

enum Release {
    Apt { archive: String },
    Dnf,
}

impl Release {
    fn read(machine: &Machine, variables: &[u8]) -> Result<Self, MachineError> {
        let mut variables = assignments(variables).map_err(|source| machine.malformed(format!("`{RELEASE}`"), Some(source.into())))?;
        let id = variables.remove("ID").unwrap_or_default();
        match (id.parse(), variables.remove("VERSION_CODENAME").filter(|codename| !codename.is_empty())) {
            (Ok(Family::Fedora), _) => Ok(Self::Dnf),
            (Ok(Family::Debian), Some(codename)) => Ok(Self::Apt { archive: format!("o=Debian,n={codename}-security,l=Debian-Security") }),
            (Ok(Family::Ubuntu), Some(codename)) => Ok(Self::Apt { archive: format!("o=Ubuntu,a={codename}-security,l=Ubuntu") }),
            (Ok(Family::Debian | Family::Ubuntu), None) => Err(machine.malformed(format!("`VERSION_CODENAME` in `{RELEASE}`"), None)),
            (Err(_), _) => Err(machine.failed(format!("install security updates on `{id}`"), None)),
        }
    }
}

// --- [CYCLE]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Work {
    Updates,
    Reboot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Baseline {
    boot: Uuid,
    kernel_packages: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Waiting(Work),
    Updating,
    Rebooting(Timestamp),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Stop {
    #[error("its machine ID changed during maintenance")]
    Replaced,
    #[error("its update unit `{unit}` ended with {failure}. Its output is in journalctl -u {unit}")]
    Failed { unit: String, failure: Failure },
    #[error("{0}")]
    Uncertain(Outstanding),
    #[error("it did not act on the reboot requested at {requested}")]
    Ignored { requested: Timestamp },
    #[error("it booted kernel {booted} where its boot configuration selected {selected}")]
    Kernel { booted: String, selected: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Wait,
    Restore(Option<Stop>),
    Start(Work),
    Stop(Stop),
    Finish { rebooted: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub system: System,
    pub update: Update,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maintenance {
    pub attempt: Attempt,
    initial_boot: Uuid,
    baseline: Baseline,
    stage: Stage,
}

impl Maintenance {
    #[must_use]
    pub fn new(System { boot, kernel_packages, .. }: &System, id: Uuid) -> Self {
        let baseline = Baseline { boot: boot.id, kernel_packages: kernel_packages.clone() };
        Self { attempt: Attempt { host: boot.host, id }, initial_boot: boot.id, baseline, stage: Stage::Waiting(Work::Updates) }
    }

    #[must_use]
    pub const fn stage(&self) -> Stage { self.stage }

    #[must_use]
    pub fn retry(self, system: &System) -> Self {
        match (self.stage, system.missed_kernel()) {
            (Stage::Waiting(Work::Reboot), Some(_)) => Self { baseline: Baseline { boot: system.boot.id, ..self.baseline }, ..self },
            (Stage::Waiting(_) | Stage::Updating | Stage::Rebooting(_), _) => self,
        }
    }

    const fn boot(&self) -> Boot { Boot { host: self.attempt.host, id: self.baseline.boot } }

    pub async fn observe(&self, machine: &Machine) -> Result<Observation, MachineError> {
        let system = System::observe(machine).await?;
        let update = match system.boot.since(self.boot()) {
            Continuity::Unchanged | Continuity::Rebooted => self.attempt.progress(machine).await?,
            Continuity::Replaced => Update::Absent,
        };
        Ok(Observation { system, update })
    }

    #[must_use]
    pub fn step(self, Observation { system, update }: Observation, now: Timestamp) -> (Self, Command) {
        const REPEAT_REBOOT: SignedDuration = SignedDuration::from_mins(1);
        let (continuity, missed) = (system.boot.since(self.boot()), system.missed_kernel().cloned());
        let observed = Baseline { boot: system.boot.id, kernel_packages: system.kernel_packages };
        let (baseline, has_new_kernel) = match continuity {
            Continuity::Rebooted => (observed, false),
            Continuity::Unchanged | Continuity::Replaced => (self.baseline.clone(), observed != self.baseline),
        };
        let current = Self { baseline, ..self };
        let needs_reboot = system.reboot_required || has_new_kernel;
        let rebooted = system.boot.id != self.initial_boot;
        match (self.stage, continuity, update) {
            (_, Continuity::Replaced, _) => (self, Command::Stop(Stop::Replaced)),
            (Stage::Waiting(Work::Reboot) | Stage::Rebooting(_), Continuity::Rebooted, _) => match missed {
                Some(selected) => (Self { stage: Stage::Waiting(Work::Reboot), ..self }, Command::Restore(Some(Stop::Kernel { booted: system.kernel, selected }))),
                None => (self, Command::Finish { rebooted }),
            },
            (Stage::Waiting(Work::Reboot), Continuity::Unchanged, _) => (Self { stage: Stage::Rebooting(now), ..self }, Command::Start(Work::Reboot)),
            (Stage::Rebooting(requested), Continuity::Unchanged, _) if system.is_stopping || now.duration_since(requested) < REPEAT_REBOOT => (self, Command::Wait),
            (Stage::Rebooting(requested), Continuity::Unchanged, _) => (Self { stage: Stage::Waiting(Work::Reboot), ..self }, Command::Restore(Some(Stop::Ignored { requested }))),
            (Stage::Waiting(Work::Updates) | Stage::Updating, _, Update::Running) => (Self { stage: Stage::Updating, ..self }, Command::Wait),
            (Stage::Waiting(Work::Updates) | Stage::Updating, _, Update::Finished) if needs_reboot => (Self { stage: Stage::Waiting(Work::Reboot), ..current }, Command::Restore(None)),
            (Stage::Waiting(Work::Updates) | Stage::Updating, _, Update::Finished) => (self, Command::Finish { rebooted }),
            (Stage::Waiting(Work::Updates), Continuity::Unchanged, Update::Uncertain(outstanding)) => (self, Command::Stop(Stop::Uncertain(outstanding))),
            (Stage::Waiting(Work::Updates), Continuity::Unchanged, Update::Absent | Update::Interrupted | Update::Failed(_)) =>
                (Self { stage: Stage::Updating, ..self }, Command::Start(Work::Updates)),
            (Stage::Waiting(Work::Updates) | Stage::Updating, Continuity::Unchanged | Continuity::Rebooted, update) => {
                let stop = match update {
                    Update::Uncertain(outstanding) => Some(Stop::Uncertain(outstanding)),
                    Update::Failed(failure) => Some(Stop::Failed { unit: self.attempt.unit(), failure }),
                    Update::Absent | Update::Interrupted | Update::Running | Update::Finished => None,
                };
                (Self { stage: Stage::Waiting(Work::Updates), ..current }, Command::Restore(stop))
            }
        }
    }

    pub async fn start(&self, machine: &Machine, work: Work) -> Result<(), MachineError> {
        match work {
            Work::Updates => self.attempt.start(machine).await,
            Work::Reboot => machine.reboot(self.boot()).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn supports(distribution: &str) -> bool { distribution.parse::<Family>().is_ok() }

impl Machine {
    pub async fn boot(&self) -> Result<Boot, MachineError> { Boot::read(self, &self.read_all([MACHINE_ID, BOOT_ID].map(Path::new), Privilege::User).await?) }

    pub async fn reboot(&self, boot: Boot) -> Result<(), MachineError> {
        const REBOOT: &str = r#"
            host=$(cat -- "$1") && current=$(cat -- "$2") || exit
            test "$host" = "$3" || { printf 'its machine ID is %s, and %s was to reboot\n' "$host" "$3" >&2; exit 1; }
            test "$current" != "$4" || exec systemctl --no-block reboot"#;
        let (host, id) = (boot.host.simple().to_string(), boot.id.to_string());
        match self.exec(shell(REBOOT, [MACHINE_ID, BOOT_ID, &host, &id]), &[], Privilege::Root).await {
            Err(failure) if failure.is_connection_lost() => Ok(()),
            dispatched => dispatched.map(drop),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use attempt::{Attempt, Failure, Outstanding, PackageCommand, Resolution, Update};
