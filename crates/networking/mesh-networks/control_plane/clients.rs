use core::{iter, ops::ControlFlow, time::Duration};

use secrecy::{ExposeSecret, SecretString};
use serde::de::{DeserializeOwned, IgnoredAny};
use zirbana_machine::commands::shell;
use zirbana_machine::facts::Distribution;
use zirbana_machine::files::Content;
use zirbana_machine::packages::{Repository, Software};
use zirbana_machine::{Machine, MachineError};

use crate::mesh::{Detachment, Presence};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Client {
    pub(crate) software: Software<'static>,
    pub(crate) repository: fn(&Distribution) -> Option<Repository>,
    pub(crate) unit: &'static str,
    pub(crate) status: &'static [&'static str],
    pub(crate) state: &'static str,
    pub(crate) remains: &'static [&'static str],
}

impl Client {
    pub(crate) async fn install(&self, machine: &Machine, within: Duration) -> Result<(), MachineError> {
        match self.report::<IgnoredAny>(machine).await? {
            ControlFlow::Continue(_) => return Ok(()),
            ControlFlow::Break(Presence::Absent) => self.software.install(machine, self.repository, within).await?,
            ControlFlow::Break(_) => (),
        }
        machine.root().exec(["systemctl", "enable", "--now", "--", self.unit]).await.map(drop)
    }

    pub(crate) async fn report<Report: DeserializeOwned>(&self, machine: &Machine) -> Result<ControlFlow<Presence, Report>, MachineError> {
        const STATUS: &str = r#"
            unit=$1 state=$2
            shift 2
            command -v -- "$1" >/dev/null || exit 0
            systemctl --quiet is-active -- "$unit" || { test ! -e "$state" || echo; exit 0; }
            exec "$@""#;
        let words = iter::chain([self.unit, self.state], self.status.iter().copied());
        match machine.root().exec(shell(STATUS).args(words)).await?.as_slice() {
            [] => Ok(ControlFlow::Break(Presence::Absent)),
            b"\n" => Ok(ControlFlow::Break(Presence::Detached { member: None, reason: Detachment::Stopped })),
            report => machine.decode(&format!("status of {}", self.unit), report).map(ControlFlow::Continue),
        }
    }

    pub(crate) async fn log_in(machine: &Machine, command: impl IntoIterator<Item = String>, key: &SecretString) -> Result<(), MachineError> {
        const PIPED: &str = r#"cat | "$@""#;
        machine.root().open(shell(PIPED).args(command)).await?.success(key.expose_secret().as_bytes()).await.map(drop)
    }

    pub(crate) async fn clear(&self, machine: &Machine) -> Result<(), MachineError> {
        const DISABLE: &str = r#"
            systemctl cat -- "$1" >/dev/null 2>&1 || exit 0
            exec systemctl disable --now -- "$1""#;
        machine.root().exec(shell(DISABLE).args([self.unit])).await?;
        machine.root().place(iter::chain([self.state], self.remains.iter().copied()).map(|folder| (folder, Content::Absent))).await.map(drop)
    }
}
