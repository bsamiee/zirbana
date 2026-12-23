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
            apt-get) apt-get -o DPkg::Lock::Timeout=-1 update -qq && DEBIAN_FRONTEND=noninteractive exec apt-get -o DPkg::Lock::Timeout=-1 install -y -qq -- "$2";;
            dnf|yum) exec "$manager" install -y -q -- "$2";;
            apk) exec apk add --no-cache -- "$2";;
            zypper) exec zypper --non-interactive install -- "$2";;
            pacman) exec pacman --noconfirm --needed -S -- "$2";;
            *) printf 'no supported package manager for %s\n' "$2" >&2; exit 127;;
        esac
    "#;
        let present = self.run(["sh", "-c", PRESENT, "sh", program], &[], Privilege::User).await?;
        match present.status {
            0 => Ok(()),
            1 | 127 => {
                self.exec(["sh", "-c", INSTALL, "sh", program, package], &[], Privilege::Root).await?;
                self.exec(["sh", "-c", PRESENT, "sh", program], &[], Privilege::User).await.map(drop)
            }
            _ => self.require_success(present, || format!("locate program `{program}`")).map(drop),
        }
    }
}
