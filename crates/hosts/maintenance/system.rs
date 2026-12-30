use std::collections::BTreeSet;
use std::path::Path;

use futures::future::join;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PENDING: &str = "/run/security-updates.pending";

pub(crate) const RUNS_REPLACED_CODE: &str = r#"
    runs_replaced_code() {
        case $(systemctl show --property=KillMode --value -- "$1") in
            process | none) systemctl show --property=MainPID --value -- "$1" ;;
            *)
                group=$(systemctl show --property=ControlGroup --value -- "$1")
                test -z "$group" || find "/sys/fs/cgroup$group" "/sys/fs/cgroup/systemd$group" -name cgroup.procs -exec cat {} + 2>/dev/null
                ;;
        esac |
            sed 's|.*|/proc/&/maps|' | xargs -r cat 2>/dev/null |
            grep -qE '^[^ ]+ ..x. .* /(usr|opt|lib[^/]*|s?bin)/.* \(deleted\)$'
    }"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Boot {
    pub host: Uuid,
    pub id: Uuid,
}

impl Boot {
    pub async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        const MACHINE_ID: &str = "/etc/machine-id";
        const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
        let files = machine.contents::<Vec<u8>>([MACHINE_ID, BOOT_ID].map(Path::new)).await?;
        let id = |path: &str| {
            let text = files.get(Path::new(path)).ok_or_else(|| machine.malformed(format!("ID in `{path}`"), None))?;
            Uuid::try_parse_ascii(text.trim_ascii()).map_err(|source| machine.malformed(format!("ID in `{path}`"), Some(source.into())))
        };
        Ok(Self { host: id(MACHINE_ID)?, id: id(BOOT_ID)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    pub boot: Boot,
    pub kernel: String,
    pub missed_kernel: Option<String>,
    pub pending: BTreeSet<String>,
}

impl System {
    pub async fn observe(machine: &Machine) -> Result<Self, MachineError> {
        const SUBJECT: &str = "kernel and pending restart";
        const FACTS: &str = r#"
            uname -r
            printf '\0'
            grubby --default-kernel 2>/dev/null ||
                awk '$1 == "set" && $2 ~ /^default=/ { entry = $2 } entry == "default=\"0\"" && $1 ~ /^linux/ { print $2; exit }' /boot/grub/grub.cfg 2>/dev/null
            printf '\0'
            find /boot -maxdepth 1 -name 'vmlinuz-*' -newerct "@$(sed -n 's/^btime //p' /proc/stat)" 2>/dev/null
            printf '\0'
            test ! -e /run/reboot-required || { test -s /run/reboot-required.pkgs && cat /run/reboot-required.pkgs; } || echo /run/reboot-required
            test ! -e "$1" || cat -- "$1"
            systemctl list-units --type=service --state=running --plain --no-legend --full | while read -r unit _; do
                ! runs_replaced_code "$unit" || echo "$unit"
            done
            printf '\0'"#;
        let root = machine.root();
        let (boot, reply) = join(Boot::observe(machine), root.exec(shell(&[RUNS_REPLACED_CODE, FACTS].join("\n")).args([PENDING]))).await;
        let reply = reply?;
        let records = machine.records::<4>(SUBJECT, &reply)?;
        let [facts] = records.as_slice() else { return Err(machine.malformed(SUBJECT, None)) };
        let [kernel, selected, written, waiting] = facts.map(String::from_utf8_lossy);
        let version = |image: &str| Path::new(image).file_name()?.to_str()?.strip_prefix("vmlinuz-").map(str::to_owned);
        let (kernel, selected) = (kernel.trim_ascii().to_owned(), version(selected.trim_ascii()));
        let written = written.lines().filter_map(version).collect::<BTreeSet<_>>();
        let missed_kernel = selected.clone().filter(|selected| *selected != kernel && !written.contains(selected));
        let next = written.into_iter().filter(|version| selected.as_ref().is_none_or(|selected| selected == version)).map(|version| format!("vmlinuz-{version}"));
        Ok(Self { boot: boot?, kernel, missed_kernel, pending: waiting.lines().map(str::to_owned).chain(next).collect() })
    }
}
