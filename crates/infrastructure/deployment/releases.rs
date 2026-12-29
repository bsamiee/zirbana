use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Producer, Segment};
use zirbana_code_hosts::Commit;
use zirbana_provisioning::graph::{Wait, waiting};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::process::Launch;
use crate::definition::target::{Apps, Target};
use crate::errors::ErrorReport;
use crate::host::{Host, Run};
use crate::plan::report::Plan;
use crate::plan::{Proposal, Review};
use crate::state::{Claim, DeploymentIdentity};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod apply;
pub mod delivery;
pub mod rollback;
pub mod runs;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub plan: Plan,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[serde_as]
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub release: Option<DeploymentIdentity>,
    pub released: BTreeSet<Name>,
    pub removed: BTreeSet<Name>,
    pub machines: BTreeMap<Name, MachineApplied>,
    #[serde_as(serialize_as = "BTreeMap<DisplayFromStr, _>")]
    pub withheld: BTreeMap<Address, BTreeMap<Producer, Wait>>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<DeploymentError>,
}

impl Outcome {
    pub(crate) fn unfinished(failed: BTreeMap<Address, DeploymentError>, withheld: BTreeMap<Address, BTreeMap<Address, Wait>>, ended: Option<DeploymentError>) -> Self {
        let failures = failed.into_iter().map(|(address, error)| error.at(address)).chain(ended).collect();
        let withheld = withheld.into_iter().map(|(address, needs)| (address, needs.into_iter().map(|(needed, wait)| (needed.into(), wait)).collect()));
        Self { withheld: withheld.collect(), failures, ..Self::default() }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineApplied {
    pub host: String,
    pub services: Vec<PublishedService>,
    pub processes: Vec<Launch>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublishedService {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub endpoint: SocketAddr,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Promotion {
    pub source: Option<Commit>,
    pub restores: Option<Uuid>,
    pub expected: Option<Fingerprint> = None,
    pub publication: Option<Uuid> = None,
}

impl Promotion {
    pub(crate) const fn delivers(&self) -> bool { self.source.is_some() && self.restores.is_none() }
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
                match process.endpoint {
                    Some(_) => writeln!(out, "{machine} {process} on {}", outcome.host)?,
                    None => writeln!(out, "{machine} {process}")?,
                }
            }
        }
        released.iter().try_for_each(|app| writeln!(out, "app {app} released"))?;
        removed.iter().try_for_each(|app| writeln!(out, "app {app} removed"))?;
        withheld.iter().filter(|(address, _)| !plan.awaiting_restore.contains_key(*address)).try_for_each(|(address, needs)| match needs.first_key_value() {
            Some(_) => writeln!(out, "{address} {}", waiting(needs)),
            None => writeln!(out, "{address} is pending, as the run ended first"),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn apply(run: &Run, document: &Document, (environment, apps): (&Target, &Apps), host: &Host) -> Result<Applied, DeploymentError> {
    match environment {
        Target::Named(name) => Box::pin(Proposal::prepare(run, document, name, apps, host).await?.apply(run)).await,
        Target::Local if !apps.is_empty() => Err(crate::definition::target::unselectable()),
        Target::Local => crate::development::apply(run, document, host).await,
    }
}

pub(crate) async fn recover(run: &Run, document: &Document, environment: &Name, host: &Host, claim: &Claim, owners: &BTreeSet<Address>) -> Result<Option<Applied>, DeploymentError> {
    let (named, state) = (crate::definition::target::environment(document, environment)?, claim.state());
    let intent = crate::definition::target::placement(document, named, &state.native())?;
    let waiting = crate::continuity::replacement::writers(&state, &intent.dependencies)?;
    let owners = owners
        .iter()
        .filter(|owner| !waiting.contains_key(*owner))
        .filter(|owner| match owner.segments() {
            [Segment::Machine(machine), Segment::Daemons] => named.machines.iter().any(|on| on.id.name() == machine),
            _ => intent.dependencies.declares(owner),
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    if owners.is_empty() {
        return Ok(None);
    }
    let apps = owners.iter().filter_map(|owner| Id::try_from(owner).ok()).collect::<Apps>();
    let (document, images) = rollback::recovery(run, document, named, host, &state, &apps).await?;
    let proposal = Box::pin(Proposal::restoring(run, &document, environment, host, &images, &apps, Review::Recovery(&owners))).await?;
    Box::pin(proposal.apply_claimed(run, claim)).await.map(Some)
}
