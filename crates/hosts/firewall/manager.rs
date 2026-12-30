use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
pub enum Manager {
    Firewalld,
    Ufw,
}

impl Manager {
    pub async fn active(machine: &Machine) -> Result<Option<Self>, MachineError> {
        const ACTIVE: &str = "
            ! systemctl is-active --quiet firewalld.service 2>/dev/null || { echo firewalld; exit; }
            test ! -x /usr/sbin/ufw || ! grep -qs '^ENABLED=yes' /etc/ufw/ufw.conf || echo ufw";
        let printed = String::from_utf8_lossy_owned(machine.exec(shell(ACTIVE)).await?);
        let active = Some(printed.trim()).filter(|name| !name.is_empty()).map(str::parse).transpose();
        active.map_err(|_| machine.malformed("active firewall manager", None))
    }

    #[must_use]
    pub const fn disabling(self) -> &'static str {
        match self {
            Self::Firewalld => "systemctl disable --now firewalld",
            Self::Ufw => "ufw disable",
        }
    }
}
