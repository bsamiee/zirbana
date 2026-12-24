use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana_provisioning::execution::{ChangeError, Failure, Fault};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::process::Launch;
use crate::development::{Lifetime, LocalEnvironment};
use crate::host::{Host, Run};
use crate::journal::ReleaseSource;
use crate::plan::{Apps, Target};
use crate::report::Plan;
use crate::report::outcomes::ErrorReport;
use crate::state::DeploymentIdentity;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub plan: Plan,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[serde_as]
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub release: Option<DeploymentIdentity>,
    pub released: BTreeSet<Name>,
    pub removed: BTreeSet<Name>,
    pub machines: BTreeMap<Name, MachineApplied>,
    #[serde_as(serialize_as = "BTreeMap<DisplayFromStr, _>")]
    pub withheld: BTreeMap<Address, BTreeSet<Address>>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    pub failures: Vec<DeploymentError>,
}

impl Outcome {
    pub(crate) fn unfinished(failed: BTreeMap<Address, Failure<Address, DeploymentError>>, withheld: BTreeMap<Address, BTreeSet<Address>>, ended: Option<DeploymentError>) -> Self {
        let (pending, failed): (Vec<_>, Vec<_>) = failed.into_iter().partition_map(|(address, failure)| match failure {
            Failure::Change(ChangeError { fault: Fault::Unfinished(_), .. }) | Failure::Effect(DeploymentError::Change(ChangeError { fault: Fault::Unfinished(_), .. })) if ended.is_some() =>
                Either::Left((address, BTreeSet::new())),
            Failure::Change(error) => Either::Right(DeploymentError::from(error)),
            Failure::Effect(error) => Either::Right(error.at(address)),
        });
        Self { withheld: withheld.into_iter().chain(pending).collect(), failures: failed.into_iter().chain(ended).collect(), ..Self::default() }
    }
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
            Self::Applied(applied) => DeploymentError::all(applied.outcome.failures).err(),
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
        let Self { plan, outcome: Outcome { released, removed, machines, withheld, .. } } = self;
        write!(out, "{plan}")?;
        for (machine, outcome) in machines {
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
        released.iter().try_for_each(|app| writeln!(out, "app {app} released"))?;
        removed.iter().try_for_each(|app| writeln!(out, "app {app} removed"))?;
        write!(out, "{}", waiting(withheld))
    }
}

pub(crate) fn waiting(withheld: &BTreeMap<Address, BTreeSet<Address>>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        withheld.iter().try_for_each(|(address, needs)| match needs.first() {
            Some(_) => writeln!(out, "{address} waits for {}", needs.iter().format(", ")),
            None => writeln!(out, "{address} is pending, as the run ended first"),
        })
    })
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn apply(run: &Run, document: &Document, (environment, apps): (&Target, &Apps), host: &Host) -> Result<Applied, DeploymentError> {
    if let Target::Named(name) = environment {
        return Box::pin(crate::plan::Proposal::prepare(run, document, (name, apps), host).await?.apply(run, None)).await;
    }
    apps.is_empty().ok_or_else(crate::plan::unselectable)?;
    let local = run.bounded(async || LocalEnvironment::declared(document, host, Lifetime::Kept, run.parallel).await).await?;
    Box::pin(local.apply(run)).await
}
