use backon::{ExponentialBuilder, Retryable};
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::commands::Privilege;
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub async fn ensure_program(&self, program: &str, package: &str) -> Result<(), MachineError> {
        const PRESENT: &str = r#"PATH="/usr/sbin:/sbin${PATH:+:$PATH}" command -v -- "$1""#;
        const INSTALL: &str = r#"
        export PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
        command -v -- "$1" >/dev/null && exit 0
        manager=$(command -v apt-get || command -v dnf || command -v yum || command -v apk || command -v zypper || command -v pacman)
        case "${manager##*/}" in
            apt-get) wait=-oDPkg::Lock::Timeout=-1; apt-get "$wait" update -qq && DEBIAN_FRONTEND=noninteractive exec apt-get "$wait" install -y -qq -- "$2";;
            dnf|yum) exec "$manager" install -y -q -- "$2";;
            apk) exec apk add --no-cache -- "$2";;
            zypper) exec zypper --non-interactive install -- "$2";;
            pacman) exec pacman --noconfirm --needed -S -- "$2";;
            *) printf 'no supported package manager for %s\n' "$2" >&2; exit 127;;
        esac
    "#;
        let present = self.run(["sh", "-c", PRESENT, "sh", program], &[], Privilege::User).await?;
        match present.status {
            ExitStatus::Exited(0) => Ok(()),
            ExitStatus::Exited(1 | 127) => {
                self.install_packages(&["sh", "-c", INSTALL, "sh", program, package], &[]).await?;
                self.exec(["sh", "-c", PRESENT, "sh", program], &[], Privilege::User).await.map(drop)
            }
            _ => self.require_success(present, || format!("locate program `{program}`")).map(drop),
        }
    }

    pub(crate) async fn install_packages(&self, command: &[&str], input: &[u8]) -> Result<(), MachineError> {
        let install = || self.exec(["env", "LC_ALL=C"].into_iter().chain(command.iter().copied()), input, Privilege::Root);
        install
            .retry(ExponentialBuilder::default().without_max_times())
            .when(|failure| {
                matches!(failure, MachineError::Command { source: CommandError { status: ExitStatus::Exited(100), stderr, .. }, .. } if stderr.lines().any(|line| {
                    line.starts_with("E: Could not get lock ") && (line.contains(". It is held by process ") || line.ends_with(": Resource temporarily unavailable)"))
                }))
            })
            .await
            .map(drop)
    }
}
