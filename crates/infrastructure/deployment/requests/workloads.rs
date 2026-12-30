use core::num::NonZero;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL};

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::application::workloads;
use crate::definition::target::Target;
use crate::host::{Host, Run};
use crate::operator::Operator;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct StartWorkload {
    #[arg(help = "The address of a manual container, manual app process or scheduled app process")]
    pub workload: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, help = "Reuse this UUID for the same workload to retrieve a previous request after a lost reply")]
    pub id: Option<Uuid>,
}

impl Operation for StartWorkload {
    type Answer<'answer> = Single<WorkloadReceipt>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        reply.send(
            &declared(lifetime, host, self.environment.name(), async |run, document| {
                let named = self.environment.environment(document)?;
                let operator = Operator::connecting(run, document, named, host);
                let started = Box::pin(workloads::start(run, &operator, &self.workload, self.id.unwrap_or_else(Uuid::now_v7))).await?;
                Ok(WorkloadReceipt { environment: operator.name(), run: started })
            })
            .await?,
        )
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct WorkloadRuns {
    #[arg(help = "A scheduled or on-demand workload address")]
    pub workload: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, default_value_t = history_limit(), help = "Number of most recent runs")]
    #[serde(default = "history_limit")]
    pub limit: NonZero<usize>,
}

impl Operation for WorkloadRuns {
    type Answer<'answer> = Single<WorkloadHistory>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        reply.send(
            &declared(lifetime, host, self.environment.name(), async |run, document| {
                let named = self.environment.environment(document)?;
                let operator = Operator::connecting(run, document, named, host);
                let runs = workloads::history(run, &operator, &self.workload, self.limit).await?;
                Ok(WorkloadHistory { environment: operator.name(), workload: self.workload, runs })
            })
            .await?,
        )
    }
}

// --- [RECEIPTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("{run}")]
pub struct WorkloadReceipt {
    pub environment: Name,
    pub run: WorkloadRun,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("Runs of {workload} in {environment}\n{}", runs.iter().format(""))]
pub struct WorkloadHistory {
    pub environment: Name,
    pub workload: Address,
    pub runs: Vec<WorkloadRun>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn history_limit() -> NonZero<usize> { const { NonZero::new(10).unwrap() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    workload run: Run StartWorkload, "Request an on-demand process or container";
    workload runs: Read WorkloadRuns, "Read scheduled and requested workload runs";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::state::invocations::{Skip, Status, Stop, WorkloadRun};
