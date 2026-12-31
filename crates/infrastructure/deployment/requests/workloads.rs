use core::num::NonZero;

use uuid::Uuid;
use zirbana::reference::Address;

use super::{operations, request};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(subject, target)]
pub struct StartWorkload {
    #[arg(help = "The address of a manual container, manual app process or scheduled app process")]
    pub workload: Address,
    #[arg(long, help = "Reuse this UUID for the same workload to retrieve a previous request after a lost reply")]
    pub id: Option<Uuid>,
}

#[request(subject, target)]
pub struct WorkloadRuns {
    #[arg(help = "A scheduled or on-demand workload address")]
    pub workload: Address,
    #[arg(long, default_value_t = WorkloadRuns::recent(), help = "Number of most recent runs")]
    #[serde(default = "WorkloadRuns::recent")]
    pub limit: NonZero<usize>,
}

impl WorkloadRuns {
    const fn recent() -> NonZero<usize> { const { NonZero::new(10).unwrap() } }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    workload run: Run StartWorkload(workload, id) = context.start_workload(&workload, id.unwrap_or_else(Uuid::now_v7)) => WorkloadRun, "Request an on-demand process or container";
    workload runs: Read WorkloadRuns(workload, limit) = context.workload_history(workload, limit) => WorkloadHistory, "Read scheduled and requested workload runs";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::application::workloads::WorkloadHistory;
pub use crate::state::invocations::{Skip, Status, Stop, Withdrawal, WorkloadRun};
