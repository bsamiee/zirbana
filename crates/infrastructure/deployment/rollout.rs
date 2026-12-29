use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Segment};
use zirbana_code_hosts::Commit;
use zirbana_provisioning::execution::{ChangeError, Fault, Pending};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::process::Launch;
use crate::development::{Lifetime, LocalEnvironment};
use crate::host::{Host, Run};
use crate::plan::{Apps, Proposal, Review, Target};
use crate::report::{ErrorReport, Plan};
use crate::state::{Claim, DeploymentIdentity};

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
    pub withheld: BTreeMap<Address, BTreeSet<Address>>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<DeploymentError>,
}

impl Outcome {
    pub(crate) fn unfinished(failed: BTreeMap<Address, DeploymentError>, withheld: BTreeMap<Address, BTreeSet<Address>>, ended: Option<DeploymentError>) -> Self {
        let (pending, failed): (Vec<_>, Vec<_>) = failed.into_iter().partition_map(|(address, error)| match error {
            DeploymentError::Change(ChangeError { fault: Fault::Unfinished(Pending::Stopped), .. }) => Either::Left((address, BTreeSet::new())),
            error => Either::Right(error.at(address)),
        });
        Self { withheld: withheld.into_iter().chain(pending).collect(), failures: failed.into_iter().chain(ended).collect(), ..Self::default() }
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
                match process.endpoint() {
                    Some(_) => writeln!(out, "{machine} {process} on {}", outcome.host)?,
                    None => writeln!(out, "{machine} {process}")?,
                }
            }
        }
        released.iter().try_for_each(|app| writeln!(out, "app {app} released"))?;
        removed.iter().try_for_each(|app| writeln!(out, "app {app} removed"))?;
        write!(out, "{}", waiting(withheld.iter().filter(|(address, _)| !plan.awaiting_restore.contains_key(*address))))
    }
}

pub(crate) fn waiting<'held>(withheld: impl IntoIterator<Item = (&'held Address, &'held BTreeSet<Address>)> + Clone + 'held) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        withheld.clone().into_iter().try_for_each(|(address, needs)| match needs.first() {
            Some(_) => writeln!(out, "{address} waits for {}", needs.iter().format(", ")),
            None => writeln!(out, "{address} is pending, as the run ended first"),
        })
    })
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn apply(run: &Run, document: &Document, (environment, apps): (&Target, &Apps), host: &Host) -> Result<Applied, DeploymentError> {
    match environment {
        Target::Named(name) => Box::pin(Proposal::prepare(run, document, name, apps, host).await?.apply(run)).await,
        Target::Local if !apps.is_empty() => Err(crate::plan::unselectable()),
        Target::Local => {
            let local = run.bounded(async || LocalEnvironment::declared(document, host, Lifetime::Kept, run.parallel).await).await?;
            Box::pin(local.apply(run)).await
        }
    }
}

pub(crate) async fn recover(run: &Run, document: &Document, environment: &Name, host: &Host, claim: &Claim, owners: &BTreeSet<Address>) -> Result<Option<Applied>, DeploymentError> {
    let (named, state) = (crate::plan::environment(document, environment)?, claim.state());
    let intent = crate::plan::placement(document, named, &state.native())?;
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
    let (document, images) = crate::rollback::recovery(document, environment, &state, &apps)?;
    let proposal = Box::pin(Proposal::restoring(run, &document, environment, host, &images, &apps, Review::Recovery(&owners))).await?;
    Box::pin(proposal.apply_claimed(run, claim)).await.map(Some)
}
