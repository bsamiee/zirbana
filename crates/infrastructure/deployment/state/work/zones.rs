use zirbana::provider::DnsZone;
use zirbana::reference::{Address, ZoneId};
use zirbana_dns::moves::{Move, Stage};
use zirbana_provisioning::record::{Record, Request};

use super::routes::{Announcement, HostnameRecords};
use super::{Infrastructure, Receipt, stored};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[stored]
pub struct ZoneMove {
    pub former: DnsZone,
    pub next: DnsZone,
}

#[stored]
pub struct ZoneMoveStage {
    pub current: Box<Move>,
}

impl ZoneMoveStage {
    pub(crate) const fn led<'zones>(&self, ZoneMove { former, next }: &'zones ZoneMove) -> (&'zones DnsZone, &'zones DnsZone) {
        if self.current.is_returning { (former, next) } else { (next, former) }
    }

    fn settle(&self, work: &ZoneMove, state: &mut Snapshot) {
        let ((declared, _), arrived) = (self.led(work), &self.current.zones.destination);
        let settled = |known: HostnameRecords| HostnameRecords { declared: Box::new(declared.clone()), publication: known.publication.carried(arrived), ..known };
        let is_named = |record: &&mut Record<Infrastructure>| HostnameRecords::of(record).is_some_and(|known| known.declared.id() == declared.id());
        for record in state.operations.values_mut().filter(is_named) {
            if let Some(Receipt::Route(known)) = record.latest.as_mut().and_then(|open| open.receipt.as_mut()) {
                *known = settled(known.clone());
            }
            record.revise_outputs::<Announcement>(settled);
        }
    }
}

impl ZoneMoveStage {
    pub(super) const fn stage(&self) -> &'static str {
        match (self.current.is_returning, self.current.stage) {
            (false, Stage::Staging) => "copying",
            (false, Stage::Delegating) => "delegating",
            (false, Stage::Draining { .. }) => "draining",
            (false, Stage::Left) => "moved",
            (true, Stage::Staging) => "copying back",
            (true, Stage::Delegating) => "delegating back",
            (true, Stage::Draining { .. }) => "draining back",
            (true, Stage::Left) => "returned",
        }
    }

    pub(super) fn effect(&self, _: &Address, request: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let work = request.work_of::<ZoneMove>().filter(|_| self.current.stage == Stage::Left && request.is_open());
        work.map(|work| move |state: &mut Snapshot| self.settle(work, state))
    }
}

zirbana::Rewrite! { Infrastructure: Move }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn zone_move(&self, zone: &ZoneId) -> Option<(&ZoneMove, ZoneMoveStage)> { moved(self.record(&Address::from(zone).operation())?) }

    pub(crate) fn zone_moves(&self) -> impl Iterator<Item = (&ZoneMove, ZoneMoveStage)> { self.operations.values().filter_map(moved) }
}

fn moved(record: &Record<Infrastructure>) -> Option<(&ZoneMove, ZoneMoveStage)> {
    let open = record.open()?;
    Some((open.work_of::<ZoneMove>()?, open.receipt_of::<ZoneMove>()?.clone()))
}
