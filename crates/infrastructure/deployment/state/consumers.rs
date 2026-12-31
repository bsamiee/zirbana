use std::collections::BTreeSet;

use zirbana::reference::{Address, Kind, Segment};

use super::Snapshot;
use super::volumes::VolumeEntry;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn consumers(&self, removed: &Address, leaving: &BTreeSet<Address>) -> impl Iterator<Item = Address> {
        let is_left = move |address: &Address| leaving.contains(address) || !is_tracked(address) && leaving.iter().any(|held| held.contains(address));
        let is_served = move |needed: &BTreeSet<Address>| matches!(removed.segments(), [Segment::Instance(_), Segment::Runtime]) && removed.parent().is_some_and(|server| needed.contains(&server));
        let volume =
            self.volumes.places().filter(move |volume| volume.filesystem().is_some_and(|filesystem| removed.contains(&filesystem))).map(VolumeEntry::owner).filter(move |owner| !is_left(owner));
        let staying = self.records.iter().filter_map(move |(address, record)| {
            let needs = |required: &BTreeSet<Address>| required.contains(removed) || is_served(required);
            let failed = record.abandoned.iter().any(|request| needs(&request.dependencies) || needs(&request.references));
            let active = !is_left(address)
                && !matches!(
                    (address.segments(), removed.kind()),
                    ([.., Segment::Attachment] | [Segment::Network(_), Segment::Ingress] | [Segment::Route(_)], _) | ([Segment::Disk(_), ..], Kind::Machine)
                )
                && record.current.iter().chain(record.open()).any(|request| needs(&request.dependencies) || needs(&request.references));
            (failed || active).then(|| address.clone())
        });
        let readers = self.services.readers(removed).filter(move |reader| !is_left(reader) && self.record(reader).is_some_and(|record| record.current.is_some())).cloned();
        volume.chain(staying).chain(readers)
    }
}

fn is_tracked(address: &Address) -> bool {
    matches!(
        address.segments(),
        [_] | [Segment::Network(_), Segment::Subnet(_) | Segment::Peering(_)]
            | [Segment::SharedFilesystem(_), Segment::Subnet(_)]
            | [.., Segment::Gateway | Segment::Tunnel]
            | [Segment::Instance(_), Segment::Runtime]
    )
}
