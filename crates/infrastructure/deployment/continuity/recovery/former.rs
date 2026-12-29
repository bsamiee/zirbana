use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, process_results};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;

use super::{Entry, Machines, Restoration, address, ensure_idle};
use crate::DeploymentError;
use crate::continuity::data::Data;
use crate::continuity::{lost_machine, refused, restoration};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "FormerDatabase")]
pub struct Retained {
    pub data: Data,
    pub location: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "FormerData")]
pub struct Plan {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub retained: Vec<Retained>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Forgotten {
    pub environment: Name,
    pub id: Uuid,
    pub removed: Vec<Retained>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Retention {
    #[display("keeps what a restore replaced until {_0}. `backup forget` removes it after that")]
    Former(#[schemars(with = "String")] Timestamp),
    #[display("is the source of an unfinished restore. Repeat its `backup restore` first, with the instance declared")]
    Source,
    #[display("was lost with its machine and waits for its archive. Run `backup restore` first")]
    Lost,
}

impl fmt::Display for Plan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Former data from {} in {} can be removed after {}", self.restoration.id, self.restoration.environment, self.restoration.keep_until)?;
        self.retained.iter().try_for_each(|former| writeln!(out, "  {} at {}", former.data, former.location))
    }
}

impl fmt::Display for Forgotten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Removed former data of restore {} in {}", self.id, self.environment)?;
        self.removed.iter().try_for_each(|former| writeln!(out, "  {} at {}", former.data, former.location))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RETENTION]

impl Restoration {
    fn former(&self) -> impl Iterator<Item = (usize, &Entry, String)> { self.entries().filter_map(|(index, entry)| Some((index, entry, self.slot(index).former_location(&entry.change)?))) }

    pub(super) fn retained(&self) -> Vec<Retained> { self.former().map(|(_, entry, location)| Retained { data: entry.data.clone(), location }).collect() }
}

pub(crate) fn retaining(state: &Snapshot) -> Result<BTreeMap<Address, Retention>, DeploymentError> {
    ensure_idle(state)?;
    let now = Timestamp::now();
    let lost = lost_machine::pins(state)?.into_owners().map(|owner| (owner, Retention::Lost));
    let sources = restoration::sources(state)?.into_iter().map(|server| (server, Retention::Source));
    let plans = state.records.iter().filter_map(|(address, record)| {
        let [Segment::Backup, Segment::Snapshot(_)] = address.segments() else { return None };
        Some(serde_path_to_error::deserialize::<_, Restoration>(&record.current.as_ref()?.work))
    });
    process_results(plans, |plans| {
        let replaced = plans.filter(|plan| plan.keep_until > now).flat_map(|plan| {
            let until = plan.keep_until;
            plan.retained().into_iter().filter_map(move |former| Some((former.data.instance()?.clone(), until)))
        });
        let former = replaced.flat_map(|(name, until)| {
            let storage = state.service_volume(&name).into_iter().flat_map(|(point, volume)| iter::once(point.replica.owner.clone()).chain(volume.disk().map(Address::from)));
            iter::once(state.services.address(&name)).chain(storage).map(move |owner| (owner, Retention::Former(until)))
        });
        former.chain(sources).chain(lost).into_grouping_map().max().into_iter().collect()
    })
    .map_err(DeploymentError::from)
}

// --- [REMOVAL]

pub(crate) async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, id: Uuid) -> Result<Plan, DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let restoration = recorded(&state, id)?;
    let retained = restoration.retained();
    (!retained.is_empty()).ok_or_else(|| refused(id, "its former data is in archives, which expire on their own"))?;
    Ok(Plan { restoration, retained })
}

fn recorded(state: &Snapshot, id: Uuid) -> Result<Restoration, DeploymentError> {
    let address = address(id)?;
    let current = state.record(&address).and_then(|record| record.current.as_ref()).ok_or_else(|| refused(id, "has no retained former data"))?;
    Ok(serde_path_to_error::deserialize(&current.work)?)
}

impl Plan {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Forgotten, DeploymentError> {
        let Self { restoration, retained } = self;
        let changed = || refused(restoration.id, "the plan names other former data than the restore kept. Plan its removal again");
        (restoration.backend == document.backend)
            .ok_or_else(|| refused(restoration.id, format_args!("the plan is for backend {}, and this definition declares {}", restoration.backend, document.backend)))?;
        (retained == restoration.retained()).ok_or_else(changed)?;
        let named = crate::definition::target::environment(document, &restoration.environment)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let command = format!("backup forget {} {}", restoration.environment, restoration.id);
        let forgetting = operator.reviewed(run, zirbana_state::Scope::everything(), command, async |review| {
            let (state, address, work) = (review.state(), restoration.address()?, serde_json::to_value(&restoration)?);
            let removed = state.record(&address).and_then(|record| record.removed());
            if removed.is_some_and(|removed| removed.work == work) {
                return Ok(());
            }
            (recorded(&state, restoration.id)? == restoration).ok_or_else(changed)?;
            (Timestamp::now() >= restoration.keep_until).ok_or_else(|| refused(restoration.id, format_args!("keeps its former data until {}", restoration.keep_until)))?;
            let former = restoration.former().map(|(index, entry, _)| (index, entry)).collect::<Vec<_>>();
            let required = former.iter().map(|(_, entry)| entry.machine.clone()).collect::<BTreeSet<_>>();
            former.iter().try_for_each(|(_, Entry { data, machine, .. })| {
                let current = data.machine(&state)?;
                (current == machine).ok_or_else(|| refused(data, format_args!("its former data is on {machine}, and it is on {current} now")))
            })?;
            let claim = review.claim;
            let machines = Machines::connect(&operator, &state, claim, &required, run.parallel).await?;
            machines.each(former.iter().copied(), async |index, entry, opened| opened.require_former(restoration.slot(index), &entry.change).await).await?;
            review.accept().await?;
            machines.each(former.iter().copied(), async |index, entry, opened| opened.forget(restoration.slot(index), &entry.change).await).await?;
            let removing = claim.record(&address, |record| {
                record.intend(&address, Action::Remove, work, Value::Null, None)?;
                record.complete(Outputs::default());
                Ok::<_, DeploymentError>(())
            });
            removing.await?
        });
        forgetting.await?;
        Ok(Forgotten { environment: restoration.environment, id: restoration.id, removed: retained })
    }
}
