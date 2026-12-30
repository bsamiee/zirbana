use core::iter::once;
use std::collections::BTreeMap;
use std::path::Path;

use bollard::models::Volume;
use zirbana::reference::{Address, FormerAddress, Id, Kind};
use zirbana_docker::{Project, volumes};

use super::records::{Receipt, VolumeIdentity};
use super::{Declaration, allocation, available, device, matches, prefix};
use crate::state::volumes::{NamedVolume, VolumeEntry};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Selection<'known, Origin> {
    pub(super) record: Option<VolumeEntry<'known>>,
    pub(super) receipt: Option<Receipt<Origin>>,
    pub(super) observed: Option<&'known Volume>,
    pub(super) name: String,
    pub(super) identity: VolumeIdentity,
}

impl<Origin> Selection<'_, Origin> {
    pub(super) fn require_unchanged(&self, project: &Project, current: Option<&Volume>, directory: Option<&Path>) -> Result<(), RecordError> {
        let difference = match (self.observed, current) {
            (None, None) => None,
            (Some(before), Some(now)) if volumes::identity(before) == volumes::identity(now) => (!matches(project, now, directory)).then_some("has another owner or mount"),
            (Some(_), Some(_) | None) | (None, Some(_)) => Some("changed during recovery"),
        };
        RecordError::retained(difference.map(|reason| format!("volume {} {reason}", self.name)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl VolumeIdentity {
    fn renamed(self, owner: &Id<{ Kind::Volume }>, is_taken: impl Fn(&Address) -> bool) -> Option<Self> {
        let archive = match self.archive {
            Some(original) if !is_taken(&original) => Some(original),
            Some(original) if *original != Address::from(&self.owner) => return None,
            None if self.owner == *owner => None,
            Some(_) | None => Some(FormerAddress::from(owner)).filter(|original| !is_taken(original)),
        };
        Some(Self { owner: owner.clone(), archive })
    }

    fn continues(&self, recorded: &NamedVolume) -> bool { self.archive == recorded.archive || recorded.archive.is_none() && self.archive.as_deref() == Some(&(&self.owner).into()) }
}

impl<M> Declaration<'_, M> {
    pub(super) fn select<'known, 'receipt, Origin: Clone + 'receipt>(
        &'known self,
        receipts: impl IntoIterator<Item = &'receipt Receipt<Origin>>,
        root: Option<&Path>,
    ) -> Result<Selection<'known, Origin>, DeploymentError> {
        let state = self.state;
        let id = &self.volume.id;
        let prefix = prefix(self.project);
        let owner = Address::from(id);
        let archive = state.archive_owners.get(&owner);
        let unrecorded = |owner: Id<{ Kind::Volume }>| {
            let original = archive.cloned().unwrap_or_else(|| (&owner).into());
            VolumeIdentity { owner, archive: Some(original) }
        };
        let names = once(id.clone()).chain(self.volume.options.aliases.iter().filter_map(|alias| Id::try_from(&**alias).ok())).collect::<Vec<_>>();
        let receipts = receipts.into_iter().map(|receipt| (receipt.volume.as_str(), receipt)).filter(|(name, _)| name.starts_with(&prefix)).collect::<BTreeMap<_, _>>();
        let volumes = self.observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let record = state.volumes.named.get_key_value(id);
        let survivor = match record {
            Some((_, recorded)) => {
                let written = receipts.get(recorded.volume.as_str()).map(|receipt| &receipt.identity);
                written
                    .is_none_or(|written| written.continues(recorded))
                    .ok_or_else(|| self.refuse(format!("the receipt of volume {} and the deployment disagree about its owner", recorded.volume)))?;
                Some((recorded.volume.clone(), written.cloned().unwrap_or_else(|| VolumeIdentity { owner: id.clone(), archive: recorded.archive.clone() })))
            }
            None => self.survivor(&names, &receipts, &volumes, root, unrecorded)?,
        };
        let (name, former) = survivor.unwrap_or_else(|| {
            let unused = match root {
                Some(_) => format!("{prefix}{}.{}", id.name(), self.request.simple()),
                None => available(&prefix, id.name(), &state.volumes, &self.observed.volumes),
            };
            (unused, unrecorded(id.clone()))
        });
        let others = receipts.values().filter(|receipt| receipt.volume != name);
        let namesake = others.clone().find(|receipt| receipt.identity.owner == *id);
        namesake.map_or(Ok(()), |receipt| Err(self.refuse(format!("volume {} still belongs to this name. Apply its rename first", receipt.volume))))?;
        let is_taken = |original: &Address| {
            let is_recorded = state.archive_owners.iter().any(|(current, held)| *current != owner && **held == *original);
            is_recorded || others.clone().any(|receipt| receipt.identity.archive.as_deref() == Some(original))
        };
        let identity = former.renamed(id, is_taken).ok_or_else(|| self.refuse("another volume already holds its archives"))?;
        (archive.is_none() || archive == identity.archive.as_ref()).ok_or_else(|| self.refuse("the volume and the deployment disagree about its original archive"))?;
        Ok(Selection { record: record.map(VolumeEntry::from), receipt: receipts.get(name.as_str()).map(|receipt| (*receipt).clone()), observed: volumes.get(name.as_str()).copied(), name, identity })
    }

    fn survivor<Origin>(
        &self,
        names: &[Id<{ Kind::Volume }>],
        receipts: &BTreeMap<&str, &Receipt<Origin>>,
        volumes: &BTreeMap<&str, &Volume>,
        root: Option<&Path>,
        unrecorded: impl Fn(Id<{ Kind::Volume }>) -> VolumeIdentity,
    ) -> Result<Option<(String, VolumeIdentity)>, DeploymentError> {
        self.observed.volumes_complete.ok_or_else(|| self.refuse("Docker could not list all volumes for recovery"))?;
        let prefix = prefix(self.project);
        let registered = receipts.iter().map(|(name, receipt)| (*name, receipt.identity.clone(), true));
        let unregistered = volumes.iter().filter(|(name, _)| !receipts.contains_key(*name)).filter_map(|(name, volume)| {
            let (allocated, _) = allocation(&prefix, name)?;
            let is_here = root.map_or(device(volume).is_none(), |root| device(volume).is_some_and(|device| device.starts_with(root)));
            Some((*name, unrecorded(Id::parse_name(allocated).ok()?), is_here))
        });
        let survivors = registered.chain(unregistered).filter(|(name, identity, _)| names.contains(&identity.owner) && self.state.volumes.find(name).is_none());
        let (here, elsewhere): (Vec<_>, Vec<_>) = survivors.partition(|(.., is_here)| *is_here);
        match (here.as_slice(), elsewhere.as_slice()) {
            ([], []) => Ok(None),
            ([(name, identity, _)], _) => Ok(Some(((*name).to_owned(), identity.clone()))),
            ([], [(name, ..), ..]) => Err(self.refuse(format!("surviving volume {name} uses different storage"))),
            ([_, _, ..], _) => Err(self.refuse("more than one surviving volume matches its name and aliases")),
        }
    }
}
