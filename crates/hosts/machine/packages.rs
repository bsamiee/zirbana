use core::time::Duration;
use std::collections::BTreeSet;

use backon::{ExponentialBuilder, Retryable};

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const MANAGER: &str = "manager=$(command -v apt-get || command -v dnf || command -v yum || command -v apk || command -v zypper || command -v pacman)";

pub(super) const PACKAGE_QUERY: &str = r#"
    export LC_ALL=C
    query() {
        missing=$1; shift
        status=0; found=$("$@" 2>&1) || status=$?
        case "$status:$found" in
            0:*) return 0;;
            "1:$missing") return 1;;
            *) printf '%s\n' "$found" >&2; return 2;;
        esac
    }
    case ${manager##*/} in
        apt-get|apt)
            packages=$(dpkg-query -W -f='${db:Status-Status} ${Package}\n') || exit
            installed() { printf '%s\n' "$packages" | grep -Fx "installed $1" >/dev/null; };;
        dnf|yum|zypper) installed() { query "package $1 is not installed" rpm -q -- "$1"; };;
        apk) installed() { query '' apk info --installed -- "$1"; };;
        pacman) installed() { query "error: package '$1' was not found" pacman -Q -- "$1"; };;
        *) printf 'no supported package manager for %s\n' "$*" >&2; exit 127;;
    esac"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub async fn ensure_program(&self, program: &str, package: &str, within: Duration) -> Result<(), MachineError> {
        const FIND: &str = r#"found=$(command -v -- "$1") && test "$(basename -- "$(readlink -f -- "$found")")" != busybox && echo "$found""#;
        let find = async || self.run(shell(FIND, [program]), &[], Privilege::User).await;
        if find().await?.stdout.is_empty() {
            self.ensure_packages(&[package], within).await?;
            self.require_success(find().await?, || format!("find `{program}` of the package `{package}`"))?;
        }
        Ok(())
    }

    pub async fn installed_packages(&self, packages: &[&str]) -> Result<BTreeSet<String>, MachineError> {
        const READ: &str = r#"
            for package do
                installed "$package" && printf '%s\0' "$package" || case $? in 1) ;; *) exit 2;; esac
            done"#;
        match packages {
            [] => Ok(BTreeSet::new()),
            packages => {
                let reply = self.exec(shell(&format!("{MANAGER}\n{PACKAGE_QUERY}\n{READ}"), packages), &[], Privilege::Root).await?;
                self.nul_records::<1>("installed packages", &reply)?
                    .into_iter()
                    .map(|[name]| str::from_utf8(name).map(str::to_owned).map_err(|source| self.malformed("package name", Some(source.into()))))
                    .collect()
            }
        }
    }

    pub async fn ensure_packages(&self, packages: &[&str], within: Duration) -> Result<(), MachineError> {
        const INSTALL: &str = r#"
            for package do
                installed "$package" || case $? in 1) set -- "$@" "$package";; *) exit 2;; esac
                shift
            done
            test "$#" -gt 0 || exit 0
            case ${manager##*/} in
                apt-get)
                    apt-get update -qq || :
                    exec apt-get --no-remove install -y -qq -- "$@";;
                dnf|yum) exec "$manager" --setopt=exit_on_lock=True install -y -q -- "$@";;
                apk) exec apk add --no-cache -- "$@";;
                zypper) exec zypper --non-interactive install -- "$@";;
                pacman) exec pacman --noconfirm --needed -S -- "$@";;
            esac"#;
        match packages {
            [] => Ok(()),
            packages => self.change_packages(&format!("{MANAGER}\n{PACKAGE_QUERY}\n{INSTALL}"), packages, &[], within).await,
        }
    }

    pub(crate) async fn change_packages(&self, script: &str, arguments: &[&str], input: &[u8], within: Duration) -> Result<(), MachineError> {
        const RESUME: &str = r#"
            export DEBIAN_FRONTEND=noninteractive
            test -z "$(ls /var/lib/dpkg/updates 2>/dev/null)" || dpkg --configure -a </dev/null || exit"#;
        let command = shell(&format!("{RESUME}\n{script}"), arguments);
        let change = || self.exec(&command, input, Privilege::Root);
        let pauses = ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(10)).without_max_times().with_total_delay(Some(within));
        change.retry(pauses).when(is_locked).await.map(drop)
    }
}

fn is_locked(failure: &MachineError) -> bool {
    const HELD: [&str; 6] =
        ["E: Could not get lock ", "locked by another process", " already locked by ", "Failed to obtain rpm transaction lock", "nable to lock database", "System management is locked by "];
    matches!(failure, MachineError::Command { source, .. } if HELD.iter().any(|held| source.diagnostic.contains(held)))
}
