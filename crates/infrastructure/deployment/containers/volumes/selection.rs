use std::collections::BTreeMap;
use std::path::Path;

use bollard::models::Volume;
use itertools::{Either, Itertools};
use zirbana::declaration::Listed;
use zirbana::reference::{Address, FormerAddress, Id, Kind};
use zirbana_docker::{Project, volumes};

use super::records::Receipt;
use super::{Declaration, allocation, available, device, matches, prefix};
use crate::DeploymentError;
use crate::state::Snapshot;
use crate::state::volumes::VolumeEntry;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Selection<'known> {
    pub(super) record: Option<VolumeEntry<'known>>,
    pub(super) written: Option<&'known Receipt>,
    pub(super) observed: Option<&'known Volume>,
    pub(super) volume: String,
    pub(super) archive: Option<FormerAddress>,
}

impl Selection<'_> {
    pub(super) fn require_unchanged(&self, project: &Project, current: Option<&Volume>, directory: Option<&Path>) -> Result<(), DeploymentError> {
        let difference = match (self.observed, current) {
            (None, None) => None,
            (Some(before), Some(now)) if volumes::identity(before) == volumes::identity(now) => (!matches(project, now, directory)).then_some("has another owner or mount"),
            (Some(_), Some(_) | None) | (None, Some(_)) => Some("changed during recovery"),
        };
        DeploymentError::retained(difference.map(|reason| format!("volume {} {reason}", self.volume)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<M> Declaration<'_, M> {
    pub(super) fn select<'known>(&'known self, state: &'known Snapshot, receipts: impl IntoIterator<Item = &'known Receipt>, root: Option<&Path>) -> Result<Selection<'known>, DeploymentError> {
        let (id, prefix, owner) = (&self.volume.id, prefix(&self.docker.project), Address::from(&self.volume.id));
        let receipts = receipts.into_iter().map(|receipt| (receipt.volume.as_str(), receipt)).filter(|(name, _)| name.starts_with(&prefix)).collect::<BTreeMap<_, _>>();
        let volumes = self.observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let record = state.volumes.at(&owner);
        let survivor = match record {
            Some(recorded) => Some(recorded.name()),
            None => self.survivor(state, &receipts, &volumes, root)?,
        };
        let volume = survivor.map_or_else(
            || match root {
                Some(_) => format!("{prefix}{}.{}", id.name(), self.request.simple()),
                None => available(&prefix, id.name(), &state.volumes, &self.observed.volumes),
            },
            str::to_owned,
        );
        let (written, observed) = (receipts.get(volume.as_str()).copied(), volumes.get(volume.as_str()).copied());
        let others = receipts.values().filter(|receipt| receipt.volume != volume).collect::<Vec<_>>();
        let namesake = others.iter().find(|receipt| receipt.owner == *id);
        namesake.map_or(Ok(()), |receipt| Err(self.refuse(format!("volume {} still belongs to this name. Apply its rename first", receipt.volume))))?;

        let known = state.archive_owners.get(&owner);
        let (former, archived) = match (written, record) {
            (Some(written), _) => (Address::from(&written.owner), written.archive.clone()),
            (None, Some(recorded)) => (owner.clone(), recorded.archive.clone()),
            (None, None) => {
                let allocated = allocation(&prefix, &volume).and_then(|(allocated, _)| Id::<{ Kind::Volume }>::parse_name(allocated).ok());
                let former = allocated.map_or_else(|| owner.clone(), |allocated| (&allocated).into());
                let archive = known.cloned().unwrap_or_else(|| former.clone().into());
                (former, Some(archive))
            }
        };
        let continues = |recorded: VolumeEntry<'_>| archived == recorded.archive || recorded.archive.is_none() && archived.as_deref() == Some(&former);
        record.is_none_or(continues).ok_or_else(|| self.refuse(format!("the receipt of volume {volume} and the deployment disagree about its owner")))?;
        let is_taken = |original: &Address| {
            let is_recorded = state.archive_owners.iter().any(|(current, held)| *current != owner && **held == *original);
            is_recorded || others.iter().any(|receipt| receipt.archive.as_deref() == Some(original))
        };
        let archive = match archived {
            Some(original) if !is_taken(&original) => Some(original),
            Some(original) if *original != former => return Err(self.refuse("another volume already holds its archives")),
            None if former == owner => None,
            Some(_) | None => Some(FormerAddress::from(id)).filter(|original| !is_taken(original)),
        };
        (known.is_none() || known == archive.as_ref()).ok_or_else(|| self.refuse("the volume and the deployment disagree about its original archive"))?;
        Ok(Selection { record, written, observed, volume, archive })
    }

    fn survivor<'known>(
        &self,
        state: &Snapshot,
        receipts: &BTreeMap<&'known str, &'known Receipt>,
        volumes: &BTreeMap<&'known str, &'known Volume>,
        root: Option<&Path>,
    ) -> Result<Option<&'known str>, DeploymentError> {
        self.observed.volumes_complete.ok_or_else(|| self.refuse("Docker could not list all volumes for recovery"))?;
        let prefix = prefix(&self.docker.project);
        let registered = receipts.iter().map(|(name, receipt)| (*name, receipt.owner.name().as_ref(), true));
        let unregistered = volumes.iter().filter(|(name, _)| !receipts.contains_key(*name)).filter_map(|(name, volume)| {
            let is_here = root.map_or(device(volume).is_none(), |root| device(volume).is_some_and(|device| device.starts_with(root)));
            Some((*name, allocation(&prefix, name)?.0, is_here))
        });
        let survivors = registered.chain(unregistered).filter(|(volume, owner, _)| self.volume.names().any(|name| *owner == name.as_ref()) && state.volumes.find(volume).is_none());
        let (here, elsewhere): (Vec<_>, Vec<_>) = survivors.partition_map(|(volume, _, is_here)| if is_here { Either::Left(volume) } else { Either::Right(volume) });
        match (here.as_slice(), elsewhere.as_slice()) {
            ([], []) => Ok(None),
            ([volume], _) => Ok(Some(*volume)),
            ([], [volume, ..]) => Err(self.refuse(format!("surviving volume {volume} uses different storage"))),
            ([_, _, ..], _) => Err(self.refuse("more than one surviving volume matches its name and aliases")),
        }
    }
}
