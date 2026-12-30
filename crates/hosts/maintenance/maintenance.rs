use core::{fmt, time::Duration};
use std::collections::BTreeSet;

use futures::future::join;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{UnitName, UnitType, Units};
use zirbana_service_manager::{ExecutedCommand, Execution, SystemState, UnitResult};
use zirbana_terminal::process::{ExitStatus, line};

use crate::errors::MaintenanceError;
use crate::system::{Boot, System};
use crate::updates::{UNIT, Updates};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Work {
    Updates,
    Restart,
}

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Settled { system: System, updates: Option<Execution> },
    Working,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    Wait(Maintenance),
    Restart { maintenance: Maintenance, pending: BTreeSet<String> },
    Complete { restarted: bool },
    Stopped(Stop),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum Stop {
    #[error("its machine ID changed during maintenance")]
    Replaced,
    #[error("its updates failed: {0}. The output is in journalctl -u {unit}", unit = UNIT)]
    Failed(Failure),
    #[error("the updates it began at {since} were interrupted, by a restart of the host or by somebody who took their unit away")]
    Interrupted { since: Timestamp },
    #[error("it did not act on the restart requested at {requested}")]
    Ignored { requested: Timestamp },
    #[error("it booted kernel {booted} where its boot loader selects {selected}")]
    Kernel { booted: String, selected: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    Command { command: Vec<String>, exit: ExitStatus },
    Timeout { command: Vec<String> },
    Unit(UnitResult),
}

impl From<Execution> for Failure {
    fn from(Execution { commands, result, .. }: Execution) -> Self {
        let failed = commands.into_iter().find_map(|ExecutedCommand { command, exit }| Some((command, exit.filter(|exit| *exit != ExitStatus::Exited(0))?)));
        match (failed, result) {
            (Some((command, _)), UnitResult::Timeout) => Self::Timeout { command },
            (Some((command, exit)), _) => Self::Command { command, exit },
            (None, result) => Self::Unit(result),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command { command, exit } => write!(out, "`{}` {exit}", line(command)),
            Self::Timeout { command } => write!(out, "`{}` took too long, and systemd ended it", line(command)),
            Self::Unit(result) => write!(out, "systemd reports {result}"),
        }
    }
}

// --- [MAINTENANCE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maintenance {
    boot: Boot,
    updates: Updates,
    within: Duration,
    retries_kernel: bool,
    work: Work,
    since: Option<Timestamp>,
    silent_since: Option<Timestamp>,
}

impl Maintenance {
    #[must_use]
    pub const fn new(boot: Boot, updates: Updates, within: Duration) -> Self { Self { boot, updates, within, retries_kernel: false, work: Work::Updates, since: None, silent_since: None } }

    #[must_use]
    pub fn with_kernel_retry(self, retries_kernel: bool) -> Self { Self { retries_kernel, ..self } }

    #[must_use]
    pub const fn work(&self) -> Work { self.work }

    #[must_use]
    pub const fn since(&self) -> Option<Timestamp> { self.since }

    #[must_use]
    pub const fn silent_since(&self) -> Option<Timestamp> { self.silent_since }

    // --- [EXECUTION]

    pub async fn perform(&self, machine: &Machine) -> Result<Answer, MaintenanceError> {
        match self.advance(machine).await {
            Err(_) if self.work == Work::Restart && self.since.is_some() => Ok(Answer::Unreachable),
            Err(failure) if machine.is_disconnected() || matches!(&failure, MaintenanceError::Machine(failure) if failure.is_connection_lost()) => Ok(Answer::Unreachable),
            answer => answer,
        }
    }

    async fn advance(&self, machine: &Machine) -> Result<Answer, MaintenanceError> {
        let units = Units::connect(machine, Scope::System).await?;
        let is_due = self.since.is_none() && Boot::observe(machine).await? == self.boot;
        match self.work {
            Work::Updates if is_due => self.updates.start(machine, &units, self.within).await?,
            Work::Restart if is_due => return Ok(units.reboot().await.map(|()| Answer::Working)?),
            Work::Updates | Work::Restart => (),
        }
        let unit = UnitName::new(UNIT, UnitType::Service);
        let (state, updates) = join(units.system_state(), units.execution(&unit)).await;
        match (state?, updates?) {
            (SystemState::Stopping, _) | (_, Some(Execution { is_running: true, .. })) => Ok(Answer::Working),
            (_, updates) => Ok(Answer::Settled { system: System::observe(machine).await?, updates }),
        }
    }

    // --- [TRANSITIONS]

    #[must_use]
    pub fn next(self, answer: Answer, now: Timestamp) -> Next {
        match answer {
            Answer::Unreachable => Next::Wait(Self { silent_since: self.silent_since.or(Some(now)), ..self }),
            Answer::Working => Next::Wait(Self { since: self.since.or(Some(now)), silent_since: None, ..self }),
            Answer::Settled { system, .. } if system.boot.host != self.boot.host => Next::Stopped(Stop::Replaced),
            Answer::Settled { system, updates } => match self.work {
                Work::Updates => self.updated(system, updates, now),
                Work::Restart => self.restarted(system, now),
            },
        }
    }

    fn updated(self, system: System, updates: Option<Execution>, now: Timestamp) -> Next {
        match updates.filter(|_| system.boot == self.boot) {
            None => Next::Stopped(Stop::Interrupted { since: self.since.unwrap_or(now) }),
            Some(execution) if execution.result != UnitResult::Success => Next::Stopped(Stop::Failed(execution.into())),
            Some(_) => match self.pending(&system) {
                pending if pending.is_empty() => system.conclude(false),
                pending => Next::Restart { maintenance: Self { work: Work::Restart, since: None, silent_since: None, ..self }, pending },
            },
        }
    }

    fn pending(&self, system: &System) -> BTreeSet<String> {
        let retried = system.missed_kernel.iter().filter(|_| self.retries_kernel).map(|version| format!("vmlinuz-{version}"));
        system.pending.iter().cloned().chain(retried).collect()
    }

    fn restarted(self, system: System, now: Timestamp) -> Next {
        const RESPONSE: SignedDuration = SignedDuration::from_mins(1);
        match self.since.unwrap_or(now) {
            _ if system.boot != self.boot => system.conclude(true),
            requested if now.duration_since(requested) < RESPONSE => Next::Wait(Self { silent_since: None, ..self }),
            requested => Next::Stopped(Stop::Ignored { requested }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl System {
    fn conclude(self, restarted: bool) -> Next {
        match self.missed_kernel {
            Some(selected) => Next::Stopped(Stop::Kernel { booted: self.kernel, selected }),
            None => Next::Complete { restarted },
        }
    }
}
