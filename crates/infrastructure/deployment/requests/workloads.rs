use core::{fmt, num::NonZero};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL};

use super::declared;
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::Target;
use crate::workloads;
pub use crate::workloads::{Skip, Status, WorkloadRun};

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct StartWorkload {
    #[arg(help = "An on-demand workload address")]
    pub workload: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, help = "Reuse this UUID for the same workload to retrieve a previous request after a lost reply")]
    pub id: Option<Uuid>,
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

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[display("{run}")]
pub struct WorkloadReceipt {
    pub environment: Name,
    pub run: WorkloadRun,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct WorkloadHistory {
    pub environment: Name,
    pub workload: Address,
    pub runs: Vec<WorkloadRun>,
}

impl fmt::Display for WorkloadHistory {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Runs of {} in {}", self.workload, self.environment)?;
        self.runs.iter().try_for_each(|run| write!(out, "{run}"))
    }
}

pub(super) async fn start(request: StartWorkload, lifetime: &Run, host: &Host) -> Result<WorkloadReceipt, DeploymentError> {
    declared(lifetime, host, request.environment.name(), async |run, document| {
        let named = request.environment.environment(document)?;
        let operator = Operator::connecting(run, document, named, host);
        let environment = operator.name();
        let started = Box::pin(workloads::start(run, &operator, &request.workload, request.id.unwrap_or_else(Uuid::now_v7))).await?;
        Ok(WorkloadReceipt { environment, run: started })
    })
    .await
}

pub(super) async fn history(request: WorkloadRuns, lifetime: &Run, host: &Host) -> Result<WorkloadHistory, DeploymentError> {
    declared(lifetime, host, request.environment.name(), async |run, document| {
        let named = request.environment.environment(document)?;
        let operator = Operator::connecting(run, document, named, host);
        let environment = operator.name();
        let runs = workloads::history(operator.store().await?, &environment, &request.workload, request.limit).await?;
        Ok(WorkloadHistory { environment, workload: request.workload, runs })
    })
    .await
}

const fn history_limit() -> NonZero<usize> { const { NonZero::new(10).unwrap() } }
