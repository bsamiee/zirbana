use core::marker::ConstParamTy;

use zirbana::reference::{Id, Kind};

use super::{Partial, operations, request};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(subject, target)]
pub struct Daemon<const ACTION: DaemonAction> {
    #[arg(help = "The daemon's address, such as daemon:sync")]
    pub name: Id<{ Kind::Daemon }>,
    #[arg(long, help = "Limit the operation to this machine in a named environment, such as machine:worker-1")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ConstParamTy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum DaemonAction {
    Status,
    Restart,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    daemon status: Read Daemon<{ DaemonAction::Status }>(name, machine) = context.daemon_status(&name, machine.as_ref()) => Partial<DaemonReport>, "Read the supervisor's state of an installed daemon";
    daemon restart: Run Daemon<{ DaemonAction::Restart }>(name, machine) = context.restart_daemon(&name, machine.as_ref()) => DaemonReport, "Ask the supervisor to restart an installed daemon";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::application::daemons::{DaemonInstance, DaemonReport};
