use std::collections::{BTreeMap, BTreeSet};

use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_machine::Machine;
use zirbana_volumes::mounts::Mount;

use super::shared::{SharedDirectory, exclusive};
use crate::DeploymentError;
use crate::application::copies::Converged;
use crate::continuity::writers::{self, Writers};
use crate::operator::Claimed;
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::PausedWriters;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn stored<'state>(state: &'state Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>) -> impl Iterator<Item = VolumeEntry<'state>> {
    state.volumes.places().filter(move |volume| volume.shared_filesystem() == Some(filesystem))
}

pub(crate) fn users(state: &Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>) -> BTreeSet<Address> {
    let volumes = stored(state, filesystem).map(VolumeEntry::owner).collect::<BTreeSet<_>>();
    let users = state.records.iter().filter(|(_, record)| record.live().any(|request| !request.dependencies.is_disjoint(&volumes)));
    users.filter_map(|(address, _)| writers::of(address)).collect()
}

pub(crate) fn withheld(state: &Snapshot, process: &ProcessReference) -> BTreeSet<ComputeTarget> {
    let members = state.replicas.get(&Address::from(process)).into_iter().flat_map(|replicas| replicas.members.values());
    let withheld = members.filter(|member| {
        let mut filesystems = member.volumes.values().filter_map(|source| state.volumes.find(&source.volume)?.shared_filesystem());
        member.on.try_as_machine_ref().is_some_and(|on| filesystems.any(|filesystem| !state.is_mounted(filesystem, on.name())))
    });
    withheld.map(|member| member.on.clone()).collect()
}

fn withheld_on(state: &Snapshot, on: &Id<{ Kind::Machine }>) -> BTreeSet<ProcessReference> {
    let target = ComputeTarget::from(on.clone());
    let processes = state.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok());
    processes.filter(|process| withheld(state, process).contains(&target)).collect()
}

// --- [PAUSE]

pub(crate) async fn running(claimed: &Claimed<'_>, filesystem: &Id<{ Kind::SharedFilesystem }>, on: &Id<{ Kind::Machine }>, paused: PausedWriters) -> Result<PausedWriters, DeploymentError> {
    let state = claimed.claim.current().await?;
    let writers = Writers::on(on.name(), stored(&state, filesystem).filter(|volume| volume.machines().any(|machine| machine == on.name())));
    Ok(claimed.observe_writers(&writers, BTreeMap::from([(on.clone(), paused)])).await?.into_values().next().unwrap_or_default())
}

pub(crate) async fn stop(claimed: &Claimed<'_>, on: &Id<{ Kind::Machine }>, writers: &PausedWriters) -> Result<Vacancy, DeploymentError> {
    claimed.stop_writers(&BTreeMap::from([(on.clone(), writers.clone())])).await?;
    let state = claimed.claim.current().await?;
    let Converged { waiting, failures, .. } = claimed.converge_copies(&state, &withheld_on(&state, on)).await?;
    DeploymentError::all(failures)?;
    let state = claimed.claim.current().await?;
    let left = withheld_on(&state, on).into_iter().map(|process| {
        let reason = waiting.get(&process).map_or_else(|| format!("still has copies on {on}"), ToString::to_string);
        Vacancy::Waiting { reason: format!("{process} {reason}") }
    });
    Ok(left.collect())
}

pub(crate) async fn start(
    claimed: &Claimed<'_>,
    machine: &Machine,
    filesystem: &Id<{ Kind::SharedFilesystem }>,
    mount: &Mount,
    on: &Id<{ Kind::Machine }>,
    writers: &PausedWriters,
) -> Result<(), DeploymentError> {
    let state = claimed.claim.current().await?;
    let exclusive = exclusive(&state, on.name()).filter_map(|volume| Some((volume.owner(), volume.shared()?)));
    for (volume, (_, directory)) in exclusive.filter(|(_, (mounted, _))| *mounted == filesystem) {
        SharedDirectory { mount: mount.clone(), directory }.connect(machine, true).await.map_err(|error| error.at(volume))?;
    }
    let unsettled = claimed.settle_apps(&users(&state, filesystem)).await?;
    let resumed = claimed.resume_writers(&BTreeMap::from([(on.clone(), writers.clone())]), |_, _, _| false).await;
    DeploymentError::all(unsettled.into_iter().chain(resumed.err()))
}
