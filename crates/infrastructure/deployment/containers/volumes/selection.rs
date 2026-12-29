use core::iter::once;
use std::collections::BTreeMap;
use std::path::Path;

use bollard::models::Volume;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::{Project, volume_identity};

use super::records::Receipt;
use super::{Declaration, allocation, available, device, matches, prefix};
use crate::state::record::{MountPoint, Retained, VolumeIdentity};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Selection<'known, Origin> {
    pub(super) record: Option<(&'known MountPoint, &'known Retained)>,
    pub(super) receipt: Option<&'known Receipt<Origin>>,
    pub(super) observed: Option<&'known Volume>,
    pub(super) name: String,
    pub(super) identity: VolumeIdentity,
}

impl<Origin> Selection<'_, Origin> {
    pub(super) fn require_unchanged(&self, project: &Project, current: Option<&Volume>, path: Option<&Path>) -> Result<(), RecordError> {
        let difference = match (self.observed, current) {
            (None, None) => None,
            (Some(before), Some(now)) if volume_identity(before) == volume_identity(now) => (!matches(project, now, path)).then_some("has another owner or mount"),
            (Some(_), Some(_) | None) | (None, Some(_)) => Some("changed during recovery"),
        };
        RecordError::retained(difference.map(|reason| format!("volume {} {reason}", self.name)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl VolumeIdentity {
    fn renamed(self, owner: &Id<{ Kind::Volume }>, is_taken: impl Fn(&Id<{ Kind::Volume }>) -> bool) -> Option<Self> {
        let archive = match self.archive {
            Some(original) if !is_taken(&original) => Some(original),
            Some(original) if original != self.owner => return None,
            None if self.owner == *owner => None,
            Some(_) | None => Some(owner.clone()).filter(|name| !is_taken(name)),
        };
        Some(Self { owner: owner.clone(), archive })
    }

    fn continues(&self, former: &Self) -> bool { self.archive == former.archive || former.archive.is_none() && self.archive.as_ref() == Some(&self.owner) }
}

impl<M> Declaration<'_, M> {
    pub(super) fn select<'known, Origin>(&'known self, receipts: impl IntoIterator<Item = &'known Receipt<Origin>>, root: Option<&Path>) -> Result<Selection<'known, Origin>, DeploymentError> {
        let state = self.state;
        let id = &self.volume.id;
        let prefix = prefix(self.project);
        let owner = Address::from(id);
        let archive = state.archive_owners.get(&owner).map(Id::<{ Kind::Volume }>::try_from).transpose()?;
        let unrecorded = |name: Id<{ Kind::Volume }>| VolumeIdentity { owner: name.clone(), archive: archive.clone().or(Some(name)) };
        let names = once(id.clone()).chain(self.volume.options.aliases.iter().filter_map(|alias| alias.try_into().ok())).collect::<Vec<_>>();
        let receipts = receipts.into_iter().map(|receipt| (receipt.volume.as_str(), receipt)).filter(|(name, _)| name.starts_with(&prefix)).collect::<BTreeMap<_, _>>();
        let volumes = self.observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let record = state.volumes.named(&owner)?;
        let survivor = match record {
            Some((_, retained)) => {
                let stored = receipts.get(retained.volume.as_str()).map(|receipt| &receipt.identity);
                let follows = |(written, recorded): (&VolumeIdentity, &VolumeIdentity)| written == recorded || recorded.owner != *id && names.contains(&written.owner) && written.continues(recorded);
                stored.zip(retained.identity()).is_none_or(follows).ok_or_else(|| self.refuse(format!("the receipt of volume {} and the deployment disagree about its owner", retained.volume)))?;
                Some((retained.volume.clone(), stored.or(retained.identity()).cloned().unwrap_or_else(|| unrecorded(id.clone()))))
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
        let is_taken = |candidate: &Id<{ Kind::Volume }>| {
            let address = Address::from(candidate);
            let is_recorded = state.archive_owners.iter().any(|(current, original)| *current != owner && *original == address);
            is_recorded || others.clone().any(|receipt| receipt.identity.archive.as_ref() == Some(candidate))
        };
        let identity = former.renamed(id, is_taken).ok_or_else(|| self.refuse("another volume already holds its archives"))?;
        (archive.is_none() || archive == identity.archive).ok_or_else(|| self.refuse("the volume and the deployment disagree about its original archive"))?;
        Ok(Selection { record, receipt: receipts.get(name.as_str()).copied(), observed: volumes.get(name.as_str()).copied(), name, identity })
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
            Some((*name, unrecorded(Id::parse_name(allocated).ok()?), device(volume).map(Path::parent) == root.map(Some)))
        });
        let survivors = registered.chain(unregistered).filter(|(name, identity, _)| names.contains(&identity.owner) && self.state.volumes.owner(name).is_none());
        let (here, elsewhere): (Vec<_>, Vec<_>) = survivors.partition(|(.., is_here)| *is_here);
        match (here.as_slice(), elsewhere.as_slice()) {
            ([], []) => Ok(None),
            ([(name, identity, _)], _) => Ok(Some(((*name).to_owned(), identity.clone()))),
            ([], [(name, ..), ..]) => Err(self.refuse(format!("surviving volume {name} uses different storage"))),
            ([_, _, ..], _) => Err(self.refuse("more than one surviving volume matches its name and aliases")),
        }
    }
}
