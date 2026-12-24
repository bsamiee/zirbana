use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use serde::Serialize;
use serde_with::serde_as;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::process::Launch;
use crate::development::{Lifetime, LocalEnvironment};
use crate::host::{Host, Run, processors};
use crate::journal::ReleaseSource;
use crate::plan::Target;
use crate::report::Plan;
use crate::report::outcomes::ErrorReport;
use crate::state::DeploymentIdentity;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub plan: Plan,
    pub release: Option<DeploymentIdentity>,
    pub machines: BTreeMap<Name, MachineApplied>,
    #[serde_as(serialize_as = "Vec<(_, ErrorReport)>")]
    pub failures: Vec<(Name, DeploymentError)>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineApplied {
    pub host: String,
    pub services: Vec<PublishedService>,
    pub processes: Vec<Launch>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedService {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub endpoint: SocketAddr,
}

#[derive(Debug, Clone, Copy)]
pub struct Promotion {
    pub source: ReleaseSource,
    pub expected: Option<Fingerprint>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ApplyReport {
    Applied(Box<Applied>),
    PartialPlan(Box<Plan>),
}

impl ApplyReport {
    pub fn of(result: Result<Applied, DeploymentError>) -> Result<Self, DeploymentError> {
        match result {
            Ok(applied) => Ok(Self::Applied(Box::new(applied))),
            Err(DeploymentError::PartialPlan(plan)) => Ok(Self::PartialPlan(plan)),
            Err(error) => Err(error),
        }
    }

    #[must_use]
    pub fn into_failure(self) -> Option<DeploymentError> {
        match self {
            Self::Applied(applied) => NEVec::try_from_vec(applied.failures).map(DeploymentError::Machines),
            Self::PartialPlan(plan) => Some(DeploymentError::PartialPlan(plan)),
        }
    }
}

impl fmt::Display for ApplyReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applied(applied) => write!(out, "{applied}"),
            Self::PartialPlan(plan) => write!(out, "{plan}"),
        }
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.plan)?;
        for (machine, outcome) in &self.machines {
            for PublishedService { instance, port, endpoint } in &outcome.services {
                writeln!(out, "{machine} {instance} port {port} at {endpoint} on {}", outcome.host)?;
            }
            for process in &outcome.processes {
                match process.endpoint() {
                    Some(_) => writeln!(out, "{machine} {process} on {}", outcome.host)?,
                    None => writeln!(out, "{machine} {process}")?,
                }
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn apply(run: &mut Run, document: &Document, environment: &Target, parallel: Option<NonZero<usize>>, host: &Host) -> Result<Applied, DeploymentError> {
    if let Target::Named(name) = environment {
        return Box::pin(crate::plan::Proposal::prepare(run, document, name, host, parallel).await?.apply(run, None)).await;
    }
    let bound = parallel.map_or_else(processors, Ok)?;
    run.bounded(async || {
        let local = LocalEnvironment::declared(document, host, Lifetime::Kept, bound).await?;
        let (plan, started) = Box::pin(local.start()).await?;
        let failures = started.err().into_iter().flatten().map(|error| (literal!(Name, LOCAL), error)).collect();
        Ok(Applied { plan, release: None, machines: BTreeMap::new(), failures })
    })
    .await
}
