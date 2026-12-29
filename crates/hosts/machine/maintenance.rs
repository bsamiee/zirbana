use core::{fmt, num::NonZero, str};
use std::sync::LazyLock;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Machine;
use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::packages::PACKAGE_QUERY;

// --- [VALUES] --------------------------------------------------------------------------

const APT: [&str; 2] = ["debian", "ubuntu"];
const DNF: [&str; 6] = ["fedora", "rhel", "centos", "rocky", "almalinux", "ol"];
const UPDATES: &str = concat!("/var/lib/", env!("CARGO_PKG_NAME"), "/updates");
static INSTALLER: LazyLock<String> = LazyLock::new(|| installer(&format!("package_query() {{\n{PACKAGE_QUERY}\n}}\n{}", include_str!("maintenance/updates.sh"))));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Boot {
    pub host: Uuid,
    pub id: Uuid,
}

#[derive(Debug)]
pub struct System {
    pub boot: Boot,
    pub kernel_packages: String,
    pub reboot_required: bool,
    pub kernel: String,
    pub default_kernel: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub host: Uuid,
    pub id: Uuid,
}

impl Attempt {
    #[must_use]
    pub fn unit(self) -> String { format!("upkeep-{}.service", self.id.simple()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display, strum::EnumString)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum PackageCommand {
    Refresh,
    Configure,
    RepairSecurity,
    Security,
    RepairDocker,
    Docker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Outstanding {
    pub attempt: Attempt,
    pub invocation: Uuid,
    pub command: PackageCommand,
}

impl fmt::Display for Outstanding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "unknown outcome of `{}` in `{}`. Inspect `journalctl _SYSTEMD_INVOCATION_ID={}` and the package history before deciding whether to retry",
            self.command,
            self.attempt.unit(),
            self.invocation.simple()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Completed,
    Retry,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("{0}")]
    Unit(String),
    #[error("`{command}` exited with status {code}")]
    Package { command: PackageCommand, code: NonZero<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Absent,
    Running,
    Interrupted,
    Uncertain(Outstanding),
    Finished,
    Failed(Failure),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn supports(distribution: &str) -> bool { APT.contains(&distribution) || DNF.contains(&distribution) }

fn installer(script: &str) -> String {
    format!(
        r#"
        set -eu
        . /etc/os-release
        case $ID in
            {}) manager=apt;;
            {}) manager=dnf;;
            *) printf 'security updates have no implementation for %s\n' "$ID" >&2; exit 1;;
        esac
        {script}"#,
        APT.join("|"),
        DNF.join("|")
    )
}

impl Machine {
    // --- [SYSTEM]

    pub async fn boot(&self) -> Result<Boot, MachineError> {
        let bytes = self.exec(["cat", "/etc/machine-id", "/proc/sys/kernel/random/boot_id"], &[], Privilege::User).await?;
        self.boot_identity(&bytes)
    }

    fn boot_identity(&self, bytes: &[u8]) -> Result<Boot, MachineError> {
        let (host, boot) = bytes.trim_ascii().split(|byte| *byte == b'\n').collect_tuple().ok_or_else(|| self.malformed("machine and boot IDs", None))?;
        let id = |field, subject| Uuid::try_parse_ascii(field).map_err(|source| self.malformed(subject, Some(source.into())));
        Ok(Boot { host: id(host, "machine ID")?, id: id(boot, "boot ID")? })
    }

    pub async fn maintenance_system(&self) -> Result<System, MachineError> {
        const SYSTEM: &str = r#"
            command -v systemd-run >/dev/null && test -d /run/systemd/system || { printf 'maintenance needs systemd\n' >&2; exit 1; }
            boot=$(cat /etc/machine-id /proc/sys/kernel/random/boot_id)
            current=$(uname -r)
            case $manager in
                apt)
                    command -v apt-get >/dev/null
                    selected=$(readlink /vmlinuz || readlink /boot/vmlinuz || :)
                    images=$(dpkg-query -W -f='${db:Status-Status}\t${binary:Package}\t${Version}\n' 'linux-image-*') || test "$?" = 1
                    packages=$(printf '%s\n' "$images" | sed -n 's/^installed\s//p');;
                dnf)
                    command -v dnf >/dev/null
                    selected=$(grubby --default-kernel 2>/dev/null || :)
                    packages=$(rpm -qa --qf '%{NAME}\t%{VERSION}-%{RELEASE}.%{ARCH}\n' 'kernel*-core');;
            esac
            packages=$(printf '%s\n' "$packages" | sort)
            case ${selected##*/} in vmlinuz-*) selected=${selected##*/vmlinuz-}; selected=${selected#vmlinuz-};; *) selected=;; esac
            reboot=
            test ! -e /run/reboot-required || reboot=yes
            printf '%s\0' "$boot" "$current" "$selected" "$reboot" "$packages"
            "#;
        let bytes = self.exec(shell(&installer(SYSTEM), [""; 0]), &[], Privilege::Root).await?;
        let records = self.nul_records::<5>("installed kernel packages", &bytes)?;
        let [[boot, kernel, selected, reboot, packages]] = records.as_slice() else { return Err(self.malformed("installed kernel packages", None)) };
        let boot = self.boot_identity(boot)?;
        let text = |field: &[u8]| str::from_utf8(field).map(str::to_owned).map_err(|source| self.malformed("kernel package", Some(source.into())));
        let default_kernel = (!selected.is_empty()).then(|| text(selected)).transpose()?;
        Ok(System { boot, kernel_packages: text(packages)?, reboot_required: *reboot == b"yes" || !selected.is_empty() && selected != kernel, kernel: text(kernel)?, default_kernel })
    }

    pub async fn reboot(&self, boot: Boot) -> Result<(), MachineError> {
        const REBOOT: &str = r#"
            test "$1" = "$(cat /etc/machine-id)" || { printf 'host changed before reboot\n' >&2; exit 1; }
            current=$(cat /proc/sys/kernel/random/boot_id) || exit
            test "$current" != "$2" || exec systemctl --no-block reboot"#;
        let command = shell(REBOOT, [boot.host.simple().to_string(), boot.id.to_string()]);
        let dispatched = self.exec(command, &[], Privilege::Root).await;
        match dispatched {
            Err(failure) if failure.is_connection_lost() => Ok(()),
            result => result.map(drop),
        }
    }

    // --- [UPDATES]

    pub async fn update_progress(&self, attempt: Attempt) -> Result<Update, MachineError> {
        let bytes = self.update_record(attempt, "inspect", "").await?;
        let subject = || format!("package command outcome in `{UPDATES}/{}`", attempt.unit());
        let status = str::from_utf8(&bytes).map_err(|source| self.malformed(subject(), Some(source.into())))?;
        let (observed, receipt) = status.split_once('\0').ok_or_else(|| self.malformed(subject(), None))?;
        let value = |key: &str| observed.lines().find_map(|line| line.strip_prefix(key));
        let state = match (value("LoadState="), value("ActiveState="), value("Result=")) {
            (Some("loaded"), Some("inactive"), _) if value("Job=").is_some_and(|job| !matches!(job, "" | "0")) => return Ok(Update::Running),
            (Some("loaded"), Some("activating" | "reloading" | "deactivating"), _) => return Ok(Update::Running),
            (Some("not-found"), ..) | (Some("loaded"), Some("inactive"), _) => Update::Absent,
            (Some("loaded"), Some("active"), Some("success")) => Update::Finished,
            (Some("loaded"), Some("failed"), Some(result)) => Update::Failed(Failure::Unit(result.to_owned())),
            _ => return Err(self.malformed("update unit status", None)),
        };
        match (receipt, state) {
            ("busy", _) => Ok(Update::Running),
            ("finished", _) => Ok(Update::Finished),
            (_, Update::Finished) => Err(self.malformed(subject(), None)),
            ("", state) => Ok(state),
            (record, state) => {
                let (invocation, command, outcome) = record.split_ascii_whitespace().collect_tuple().ok_or_else(|| self.malformed(subject(), None))?;
                let command = command.parse::<PackageCommand>().map_err(|_| self.malformed(subject(), None))?;
                match (outcome, state) {
                    ("running", _) => {
                        let invocation = Uuid::try_parse(invocation).map_err(|source| self.malformed(subject(), Some(source.into())))?;
                        Ok(Update::Uncertain(Outstanding { attempt, invocation, command }))
                    }
                    ("ready" | "0", Update::Absent) => Ok(Update::Interrupted),
                    ("ready" | "0", state) => Ok(state),
                    (code, _) => {
                        let code = code.parse::<NonZero<u8>>().map_err(|source| self.malformed(subject(), Some(source.into())))?;
                        Ok(Update::Failed(Failure::Package { command, code }))
                    }
                }
            }
        }
    }

    pub async fn start_updates(&self, attempt: Attempt) -> Result<(), MachineError> {
        const START: &str = r#"
            unit=$1 directory=$2 host=$3 worker=$4
            test "$host" = "$(cat /etc/machine-id)" || { printf 'host changed before starting %s\n' "$unit" >&2; exit 1; }
            exec systemd-run --unit "$unit" --description "$unit" --service-type=oneshot --remain-after-exit --no-block -- sh -c "$worker" sh start "$directory" "$unit" "$host""#;
        static WORKER: LazyLock<String> = LazyLock::new(|| INSTALLER.replace('$', "$$"));
        let unit = attempt.unit();
        let command = shell(START, [unit.as_str(), UPDATES, &attempt.host.simple().to_string(), WORKER.as_str()]);
        let reply = self.run(command, &[], Privilege::Root).await?;
        self.require_success(reply, || format!("start update unit `{unit}`")).map(drop)
    }

    pub async fn reset_updates(&self, attempt: Attempt) -> Result<(), MachineError> { self.update_record(attempt, "reset", "").await.map(drop) }

    pub async fn resolve_update(&self, outstanding: &Outstanding, resolution: Resolution) -> Result<(), MachineError> {
        let action = match resolution {
            Resolution::Completed => "complete",
            Resolution::Retry => "retry",
        };
        let claim = format!("{}:{}", outstanding.invocation.simple(), outstanding.command);
        self.update_record(outstanding.attempt, action, &claim).await.map(drop)
    }

    pub async fn end_updates(&self, attempt: Attempt) -> Result<(), MachineError> { self.update_record(attempt, "end", "").await.map(drop) }

    async fn update_record(&self, attempt: Attempt, action: &str, claim: &str) -> Result<Vec<u8>, MachineError> {
        let unit = attempt.unit();
        let command = shell(&INSTALLER, [action, UPDATES, &unit, &attempt.host.simple().to_string(), claim]);
        let reply = self.run(command, &[], Privilege::Root).await?;
        self.require_success(reply, || format!("{action} update unit `{unit}`"))
    }
}
