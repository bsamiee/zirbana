use core::{fmt, iter};
use std::collections::BTreeMap;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id};
use zirbana_provisioning::errors::ChangeError;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;

use super::{Open, server};
use crate::DeploymentError;
use crate::continuity::replacement::Machines;
use crate::continuity::{lost_machine, refused, restoration};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::work::continuity::{CompletedRestore, DataChange, FormerData, Restoration, RestoreOutcome, RestoredData};
use crate::state::work::{Resource, Work};
use crate::state::{Snapshot, environment_scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "FormerData")]
pub struct Plan {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub retained: Vec<FormerData>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Forgotten {
    pub environment: Name,
    pub id: Uuid,
    pub removed: Vec<FormerData>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Retention {
    #[display("keeps what a restore replaced until {_0}. `backup forget` removes it after that")]
    Former(#[schemars(with = "String")] Timestamp),
    #[display("is the source of an unfinished restore. Repeat its `backup restore` with the instance declared, or give it up with `--withdraw`")]
    Source,
    #[display("is part of an unfinished restore. Repeat its `backup restore`, or give it up with `--withdraw`")]
    Restoring,
    #[display("was lost with its machine or partly overwritten by a restore, and waits for its archive. Run `backup restore` first")]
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

fn replaced<'plan>(restoration: &'plan Restoration, outcomes: &'plan BTreeMap<usize, RestoreOutcome>) -> impl Iterator<Item = (usize, &'plan RestoredData, String)> {
    let restored = restoration.entries().filter(|(index, _)| outcomes.get(index) == Some(&RestoreOutcome::Restored));
    restored.filter_map(|(index, entry)| Some((index, entry, entry.change.former_location(restoration.id)?)))
}

pub(super) fn retained(restoration: &Restoration, outcomes: &BTreeMap<usize, RestoreOutcome>) -> Vec<FormerData> {
    replaced(restoration, outcomes).map(|(_, entry, location)| FormerData { data: entry.data.clone(), location }).collect()
}

pub(super) fn completed(state: &Snapshot) -> impl Iterator<Item = (Timestamp, &Restoration, &CompletedRestore)> {
    state.records.values().filter_map(|record| {
        let request = record.current.as_ref()?;
        let Work::Restoration(restoration) = &request.work else { return None };
        Some((request.outcome.as_ref()?.at, restoration, Restoration::outputs(&request.outputs()?.values)?))
    })
}

pub(crate) fn retaining(state: &Snapshot) -> BTreeMap<Address, Retention> {
    let (now, awaited) = (Timestamp::now(), lost_machine::Awaited::of(state));
    let lost = awaited.owners().map(|owner| (owner.clone(), Retention::Lost));
    let sources = restoration::sources(state).into_iter().map(|server| (server, Retention::Source));
    let standing = |instance: &Name| {
        let storage = state.service_volumes(instance).flat_map(|volume| iter::once(volume.owner()).chain(volume.filesystem()));
        iter::once(state.services.address(instance)).chain(storage).collect::<Vec<_>>()
    };
    let replaced = completed(state).filter(|(_, restoration, _)| restoration.keep_until > now);
    let replaced = replaced.flat_map(|(_, restoration, completed)| retained(restoration, &completed.outcomes).into_iter().map(|former| (former, Retention::Former(restoration.keep_until))));
    let former = replaced.filter_map(|(former, retention)| Some((former.data.instance()?.clone(), retention)));
    let open = Open::of(state);
    let entries = || open.iter().flat_map(|open| &open.work.entries);
    let restoring = entries().filter_map(|entry| entry.data.instance()).map(|instance| (instance.clone(), Retention::Restoring));
    let servers = former.chain(restoring).chain(server::retaining(state)).flat_map(|(instance, retention)| standing(&instance).into_iter().map(move |address| (address, retention)));
    let owned = entries().filter_map(|entry| entry.data.owner()).map(|owner| (owner.clone(), Retention::Restoring));
    servers.chain(owned).chain(sources).chain(lost).into_grouping_map().max().into_iter().collect()
}

// --- [REMOVAL]

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, id: Uuid) -> Result<Plan, DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let (restoration, completed) = recorded(&state, id)?;
    let retained = retained(restoration, &completed.outcomes);
    (!retained.is_empty()).ok_or_else(|| refused(id, "its former data is in archives, which expire on their own"))?;
    Ok(Plan { restoration: restoration.clone(), retained })
}

fn recorded(state: &Snapshot, id: Uuid) -> Result<(&Restoration, &CompletedRestore), DeploymentError> {
    let found = completed(state).find(|(_, restoration, _)| restoration.id == id).map(|(_, restoration, completed)| (restoration, completed));
    found.ok_or_else(|| refused(id, "has no retained former data"))
}

impl Plan {
    pub async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Forgotten, DeploymentError> {
        let Self { restoration, retained: reviewed } = self;
        let changed = || refused(restoration.id, "the plan names other former data than the restore kept. Plan its removal again");
        (*restoration.backend == document.backend)
            .ok_or_else(|| refused(restoration.id, format_args!("the plan is for backend {}, and this definition declares {}", restoration.backend, document.backend)))?;
        let named = crate::definition::target::environment(document, &restoration.environment)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let command = format!("backup forget {} {}", restoration.environment, restoration.id);
        let forgetting = operator.reviewed(run, environment_scope(), command, async |review| {
            let (state, address) = (review.state(), restoration.address()?);
            let removed = state.record(&address).and_then(|record| record.removed());
            if removed.is_some_and(|removed| matches!(&removed.work, Work::Restoration(work) if *work == restoration)) {
                return Ok(());
            }
            let (current, completed) = recorded(&state, restoration.id)?;
            (*current == restoration && retained(current, &completed.outcomes) == reviewed).ok_or_else(changed)?;
            (Timestamp::now() >= restoration.keep_until).ok_or_else(|| refused(restoration.id, format_args!("keeps its former data until {}", restoration.keep_until)))?;
            let former = replaced(current, &completed.outcomes).map(|(index, entry, _)| (index, entry)).collect::<Vec<_>>();
            former.iter().try_for_each(|(_, entry)| {
                let (now, machines) = (entry.data.machine(&state)?, || entry.machines().map(Id::name));
                let system = entry.data.instance().and_then(|instance| state.replication(instance)).map(|held| held.system);
                let is_replicated = matches!(&entry.change, DataChange::Postgres { restoration, .. } if Some(restoration.system) == system);
                (is_replicated || machines().any(|machine| machine == now))
                    .ok_or_else(|| refused(&entry.data, format_args!("its former data is on {}, and it is on {now} now", machines().format(", "))))
            })?;
            let claim = review.accept().await?;
            let machines = Machines::new(&operator, &state, claim, run.parallel);
            let forgetting = stream::iter(former).then(async |(index, entry)| {
                claim.admit().await?;
                let destination = machines.open(entry).await?.destination(restoration.id, &entry.change)?;
                destination.forget(completed.databases.get(&index)).await
            });
            DeploymentError::all(forgetting.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))?;
            let removing = claim.record(&address, |record| {
                record.intend(&address, Action::Remove, restoration.clone().into(), None, None)?;
                record.complete(Outputs::default());
                Ok::<_, ChangeError<Address>>(())
            });
            Ok(removing.await??)
        });
        forgetting.await?;
        Ok(Forgotten { environment: restoration.environment.0, id: restoration.id, removed: reviewed })
    }
}
