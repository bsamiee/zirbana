use std::collections::BTreeMap;

use serde_json::Value;
use zirbana::reference::{Address, Collision, FormerAddress, Kind, Renaming, Rewrite, Rewriter};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Outcome, Record, Request};
use zirbana_state::{Scope, StateFailure};

use super::Snapshot;
use super::work::Infrastructure;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl Rewrite<Infrastructure> for Outputs<Infrastructure> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { Self { values: self.values.rewritten(rewriter), secrets: self.secrets.rewritten(rewriter) } }
}

impl Rewrite<Infrastructure> for Outcome<Infrastructure> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { Self { result: self.result.map(|outputs| outputs.rewritten(rewriter)), ..self } }
}

impl Rewrite<Infrastructure> for Request<Infrastructure> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        Self {
            work: self.work.rewritten(rewriter),
            inputs: self.inputs.rewritten(rewriter),
            dependencies: Rewrite::<Infrastructure>::rewritten(self.dependencies, rewriter),
            references: Rewrite::<Infrastructure>::rewritten(self.references, rewriter),
            scope: Rewrite::<Infrastructure>::rewritten(self.scope, rewriter),
            receipt: self.receipt.rewritten(rewriter),
            secrets: self.secrets.rewritten(rewriter),
            outcome: self.outcome.rewritten(rewriter),
            ..self
        }
    }
}

impl Rewrite<Infrastructure> for Record<Infrastructure> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.map(|request| request.rewritten(rewriter)) }
}

impl Rewrite<Infrastructure> for Scope {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.map(|text| text.parse::<Address>().map_or_else(|_| text.to_owned(), |address| rewriter.address(address).to_string())) }
}

impl Rewrite<Infrastructure> for Value {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        match self {
            Self::String(text) => Self::String(rewriter.text(text)),
            Self::Array(items) => Self::Array(items.rewritten(rewriter)),
            Self::Object(fields) => Self::Object(fields.into_iter().map(|(name, value)| (name, value.rewritten(rewriter))).collect()),
            Self::Null | Self::Bool(_) | Self::Number(_) => self,
        }
    }
}

// --- [SNAPSHOTS]

pub(crate) fn archive_owners<'owner>(
    owners: impl IntoIterator<Item = &'owner Address>,
    recorded: BTreeMap<Address, FormerAddress>,
    renaming: &mut Renaming<'_>,
    is_reserved: impl Fn(&Address) -> bool,
) -> BTreeMap<Address, FormerAddress> {
    let owners = owners.into_iter().filter(|owner| matches!(owner.kind(), Kind::Bucket | Kind::Volume) && !is_reserved(owner));
    let originals = owners.map(|owner| (owner.clone(), owner.clone().into())).chain(recorded).collect::<BTreeMap<_, _>>();
    let mut current = Rewrite::<Infrastructure>::rewritten(originals, renaming);
    current.retain(|owner, original| *owner != **original);
    current
}

pub(crate) fn conflict(Collision { key }: Collision) -> StateFailure { StateFailure::conflict(&key, "would hold two records after the rename") }

impl Snapshot {
    pub(super) fn relocated(self, renaming: &mut Renaming<'_>, stored: &zirbana_state::Snapshot<Address, Self>) -> Self {
        let volumes = self.volumes.named.keys().map(Address::from).collect::<Vec<_>>();
        let retained = self.services.owners().filter(|owner| stored.get(owner).is_none());
        let owners = self.records.keys().chain(&volumes).chain(retained);
        let archive_owners = archive_owners(owners, self.archive_owners.clone(), renaming, |owner| {
            let is_excluded = stored.get(owner).and_then(|part| part.volumes.named_at(owner)).is_some_and(|(_, volume)| volume.archive.is_none());
            is_excluded || stored.iter().any(|(_, part)| part.archive_owners.values().any(|original| **original == *owner))
        });
        Self { archive_owners, ..Self { archive_owners: BTreeMap::new(), ..self }.rewritten(renaming) }
    }
}
