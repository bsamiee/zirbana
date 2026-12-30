use std::collections::{BTreeMap, BTreeSet};

use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_volumes::mounts::Mount;

use super::{records, shared};
use crate::DeploymentError;
use crate::application::copies::{Converged, Waiting};
use crate::continuity::replacement::{self, Machines, Writers};
use crate::host::Run;
use crate::machines::filesystems;
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::volumes::{Mounts, NamedStorage, VolumeEntry};
use crate::state::work::continuity::PausedWriters;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn stored<'state>(state: &'state Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>) -> impl Iterator<Item = VolumeEntry<'state>> {
    state.volumes.with_former().filter(move |volume| volume.shared_filesystem() == Some(filesystem))
}

pub(crate) fn users(state: &Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>) -> BTreeSet<Address> {
    let volumes = stored(state, filesystem).map(VolumeEntry::owner).collect::<BTreeSet<_>>();
    let users = state.records.iter().filter(|(_, record)| record.live().any(|request| !request.dependencies.is_disjoint(&volumes)));
    users.filter_map(|(address, _)| replacement::writer(address)).collect()
}

pub(crate) fn withheld(state: &Snapshot, process: &ProcessReference) -> BTreeSet<ComputeTarget> {
    let members = state.replicas.get(&Address::from(process)).into_iter().flat_map(|replicas| replicas.members.values());
    let withheld = members.filter(|member| {
        let mut filesystems = member.volumes.values().filter_map(|source| state.volumes.find(&source.volume)?.shared_filesystem());
        member.on.try_as_machine_ref().is_some_and(|on| filesystems.any(|filesystem| !filesystems::stands(state, filesystem, on.name())))
    });
    withheld.map(|member| member.on.clone()).collect()
}

fn withheld_on(state: &Snapshot, on: &Id<{ Kind::Machine }>) -> BTreeSet<ProcessReference> {
    let target = ComputeTarget::from(on.clone());
    let processes = state.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok());
    processes.filter(|process| withheld(state, process).contains(&target)).collect()
}

// --- [PAUSE]

pub(crate) async fn running(machines: &Machines<'_>, filesystem: &Id<{ Kind::SharedFilesystem }>, on: &Name, paused: PausedWriters) -> Result<PausedWriters, DeploymentError> {
    let state = machines.claim.current().await?;
    let volumes = stored(&state, filesystem).filter(|volume| volume.machines().any(|machine| machine == on));
    Writers::on(on, volumes).running(machines, &state, on, paused).await
}

pub(crate) async fn stop(run: &Run, machines: &Machines<'_>, on: &Id<{ Kind::Machine }>, writers: &PausedWriters) -> Result<Vacancy, DeploymentError> {
    let Machines { operator, claim, .. } = machines;
    replacement::stop(machines, &BTreeMap::from([(on.clone(), writers.clone())])).await?;
    let state = claim.current().await?;
    let Converged { waiting, failed, .. } = replacement::converge(run, operator, &state, &withheld_on(&state, on)).await?;
    DeploymentError::all(replacement::failures(failed))?;
    let state = claim.current().await?;
    let left = withheld_on(&state, on).into_iter().map(|process| {
        let reason = waiting.get(&process).map_or_else(|| format!("still has copies on {on}"), ToString::to_string);
        Vacancy::Waiting { reason: format!("{process} {reason}") }
    });
    Ok(left.collect())
}

pub(crate) async fn start(
    run: &Run,
    machines: &Machines<'_>,
    (filesystem, mount): (&Id<{ Kind::SharedFilesystem }>, &Mount),
    on: &Id<{ Kind::Machine }>,
    writers: &PausedWriters,
) -> Result<(), DeploymentError> {
    let state = machines.claim.current().await?;
    let machine = &records::machine(&machines.reach(on.name()).await?.docker);
    let own = ComputeTarget::from(on.clone());
    let exclusive = stored(&state, filesystem).filter_map(VolumeEntry::named).filter_map(|(id, volume)| match &volume.storage {
        NamedStorage::Shared { directory, mounts: Mounts::Single { target: Some(target), .. }, .. } if *target == own => Some((id, *directory)),
        _ => None,
    });
    for (id, directory) in exclusive {
        shared::connect(machine, mount, directory, true).await.map_err(|error| error.at(Address::from(id)))?;
    }
    let is_expected = |waiting: &Waiting| matches!(waiting, Waiting::Claimed(_) | Waiting::Unavailable { .. } | Waiting::Short { .. });
    let unsettled = replacement::settle_copies(run, machines.operator, &state, &users(&state, filesystem), is_expected).await?;
    let resumed = replacement::resume(machines, &BTreeMap::from([(on.clone(), writers.clone())]), |_, _, _| false).await;
    DeploymentError::all(unsettled.into_iter().chain(resumed.err()))
}
