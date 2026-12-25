use core::time::Duration;

use backon::{ExponentialBuilder, Retryable};

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub async fn ensure_program(&self, program: &str, package: &str, within: Duration) -> Result<(), MachineError> {
        const INSTALL: &str = r#"
            manager=$(command -v apt-get || command -v dnf || command -v yum || command -v apk || command -v zypper || command -v pacman)
            case ${manager##*/} in
                apt-get) apt-get update -qq || :; exec apt-get install -y -qq -- "$1";;
                dnf|yum) exec "$manager" --setopt=exit_on_lock=True install -y -q "$1";;
                apk) exec apk add --no-cache -- "$1";;
                zypper) exec zypper --non-interactive install -- "$1";;
                pacman) exec pacman --noconfirm --needed -S -- "$1";;
                *) printf 'no supported package manager for %s\n' "$1" >&2; exit 127;;
            esac"#;
        const FIND: &str = r#"found=$(command -v -- "$1") && test "$(basename -- "$(readlink -f -- "$found")")" != busybox && echo "$found""#;
        let find = async || self.run(shell(FIND, [program]), &[], Privilege::User).await;
        if find().await?.stdout.is_empty() {
            self.install_packages(INSTALL, package, &[], within).await?;
            self.require_success(find().await?, || format!("find `{program}` of the package `{package}`"))?;
        }
        Ok(())
    }

    pub(crate) async fn install_packages(&self, script: &str, argument: &str, input: &[u8], within: Duration) -> Result<(), MachineError> {
        const RESUME: &str = r#"
            export DEBIAN_FRONTEND=noninteractive
            test -z "$(ls /var/lib/dpkg/updates 2>/dev/null)" || dpkg --configure -a </dev/null || :"#;
        let command = shell(&format!("{RESUME}\n{script}"), [argument]);
        let install = || self.exec(&command, input, Privilege::Root);
        let pauses = ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(10)).without_max_times().with_total_delay(Some(within));
        install.retry(pauses).when(is_locked).await.map(drop)
    }
}

fn is_locked(failure: &MachineError) -> bool {
    const HELD: [&str; 5] = ["E: Could not get lock ", " already locked by ", "Failed to obtain rpm transaction lock", "nable to lock database", "System management is locked by "];
    matches!(failure, MachineError::Command { source, .. } if HELD.iter().any(|held| source.diagnostic.contains(held)))
}
