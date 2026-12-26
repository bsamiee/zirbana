use core::str;

use uuid::Uuid;

use crate::Machine;
use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::packages::PACKAGE_QUERY;

// --- [VALUES] --------------------------------------------------------------------------

const APT: [&str; 2] = ["debian", "ubuntu"];
const DNF: [&str; 6] = ["fedora", "rhel", "centos", "rocky", "almalinux", "ol"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct System {
    pub boot: Uuid,
    pub kernel_packages: String,
    pub reboot_required: bool,
    pub kernel: String,
    pub default_kernel: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Absent,
    Running,
    Finished,
    Failed(String),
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
            {}) manager=apt; command -v apt-get >/dev/null;;
            {}) manager=dnf; command -v dnf >/dev/null;;
            *) printf 'security updates have no implementation for %s\n' "$ID" >&2; exit 1;;
        esac
        {script}"#,
        APT.join("|"),
        DNF.join("|")
    )
}

impl Machine {
    pub async fn boot(&self) -> Result<Uuid, MachineError> {
        let bytes = self.exec(["cat", "/proc/sys/kernel/random/boot_id"], &[], Privilege::User).await?;
        Uuid::try_parse_ascii(bytes.trim_ascii()).map_err(|source| self.malformed("boot ID", Some(source.into())))
    }

    pub async fn maintenance_system(&self) -> Result<System, MachineError> {
        const SYSTEM: &str = r#"
            command -v systemd-run >/dev/null && test -d /run/systemd/system || { printf 'maintenance needs systemd\n' >&2; exit 1; }
            boot=$(cat /proc/sys/kernel/random/boot_id)
            current=$(uname -r)
            case $manager in
                apt)
                    selected=$(readlink /vmlinuz || readlink /boot/vmlinuz || :)
                    images=$(dpkg-query -W -f='${db:Status-Status}\t${binary:Package}\t${Version}\n' 'linux-image-*') || test "$?" = 1
                    packages=$(printf '%s\n' "$images" | sed -n 's/^installed\s//p');;
                dnf)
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
        let boot = Uuid::try_parse_ascii(boot).map_err(|source| self.malformed("boot ID", Some(source.into())))?;
        let text = |field: &[u8]| str::from_utf8(field).map(str::to_owned).map_err(|source| self.malformed("kernel package", Some(source.into())));
        let default_kernel = (!selected.is_empty()).then(|| text(selected)).transpose()?;
        Ok(System { boot, kernel_packages: text(packages)?, reboot_required: *reboot == b"yes" || !selected.is_empty() && selected != kernel, kernel: text(kernel)?, default_kernel })
    }

    pub async fn update_progress(&self, unit: &str) -> Result<Update, MachineError> {
        let reply = self.run(["systemctl", "show", "--property=LoadState,ActiveState,Result,Job", unit], &[], Privilege::Root).await?;
        let observed = String::from_utf8_lossy(&reply.stdout);
        let value = |key: &str| {
            observed.lines().find_map(|line| {
                let (field, value) = line.split_once('=')?;
                (field == key).then_some(value)
            })
        };
        match (value("LoadState"), value("ActiveState"), value("Result")) {
            (Some("not-found"), ..) => Ok(Update::Absent),
            (Some("loaded"), Some("inactive"), _) if value("Job").is_some_and(|job| !matches!(job, "" | "0")) => Ok(Update::Running),
            (Some("loaded"), Some("activating" | "reloading" | "deactivating"), _) => Ok(Update::Running),
            (Some("loaded"), Some("active"), Some("success")) => Ok(Update::Finished),
            (Some("loaded"), Some("failed"), Some(result)) => Ok(Update::Failed(result.to_owned())),
            _ => self.require_success(reply, || format!("read update unit `{unit}`")).and_then(|_| Err(self.malformed("update unit status", None))),
        }
    }

    pub async fn start_updates(&self, unit: &str) -> Result<(), MachineError> {
        const PATCH: &str = r#"
            services= pins=
            for service in containerd.service docker.service; do
                ! systemctl is-active --quiet "$service" || services="$services $service"
            done
            restore() {
                result=$?
                test -z "$pins" || rm -f -- "$pins" || result=1
                for service in $services; do
                    pid=$(systemctl show --property=MainPID --value "$service") || { result=1; continue; }
                    case $(readlink "/proc/$pid/exe" 2>/dev/null || :) in
                        *' (deleted)') systemctl restart "$service" || result=1;;
                        *) systemctl start "$service" || result=1;;
                    esac
                done
                exit "$result"
            }
            trap restore EXIT
            apt() { apt-get -y -o DPkg::Lock::Timeout=300 -o Dpkg::Options::=--force-confold "$@"; }
            case $manager in
                apt)
                    export DEBIAN_FRONTEND=noninteractive
                    pins=$(mktemp)
                    case $ID in
                        debian) security="o=Debian,n=$VERSION_CODENAME-security,l=Debian-Security";;
                        ubuntu) security="o=Ubuntu,a=$VERSION_CODENAME-security,l=Ubuntu";;
                    esac
                    printf 'Package: *\nPin: release %s\nPin-Priority: 990\n\nPackage: *\nPin: release *\nPin-Priority: -1\n' "$security" > "$pins"
                    apt -o APT::Update::Error-Mode=any update
                    dpkg --configure -a
                    apt -o Dir::Etc::Preferences="$pins" -o APT::Default-Release= --no-remove --with-new-pkgs upgrade;;
                dnf) dnf -y upgrade --security;;
            esac"#;
        const DOCKER: &str = r#"
            set -- docker-ce docker-ce-cli containerd.io docker-compose-plugin docker-ce-rootless-extras docker-buildx-plugin \
                docker-model-plugin docker-sbx docker.io docker-compose-v2 moby-engine docker-cli containerd runc
            for package do
                installed "$package" && set -- "$@" "$package" || case $? in 1) ;; *) exit 2;; esac
                shift
            done
            case $manager:$# in
                *:0) ;;
                apt:*) apt --no-remove --only-upgrade install -- "$@";;
                dnf:*) dnf -y upgrade -- "$@";;
            esac"#;
        let script = installer(&[PATCH, PACKAGE_QUERY, DOCKER].join("\n")).replace('$', "$$");
        self.exec(["systemd-run", "--unit", unit, "--property=Type=oneshot", "--remain-after-exit", "--no-block", "--", "sh", "-c", &script], &[], Privilege::Root).await.map(drop)
    }

    pub async fn end_updates(&self, unit: &str) -> Result<(), MachineError> { self.exec(["systemctl", "stop", unit], &[], Privilege::Root).await.map(drop) }

    pub async fn reset_updates(&self, unit: &str) -> Result<(), MachineError> { self.exec(["systemctl", "reset-failed", unit], &[], Privilege::Root).await.map(drop) }

    pub async fn reboot(&self, boot: Uuid) -> Result<(), MachineError> {
        let command = shell(r#"current=$(cat /proc/sys/kernel/random/boot_id) || exit; test "$current" != "$1" || exec systemctl --no-block reboot"#, [boot.to_string()]);
        let dispatched = self.exec(command, &[], Privilege::Root).await;
        match dispatched {
            Err(failure) if failure.is_connection_lost() => Ok(()),
            result => result.map(drop),
        }
    }
}
