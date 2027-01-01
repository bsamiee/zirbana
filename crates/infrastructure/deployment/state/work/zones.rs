use zirbana::provider::DnsZone;
use zirbana::reference::{Address, ZoneId};
use zirbana_dns::moves::{Move, Stage};
use zirbana_provisioning::procedure;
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
        let work = request.work_of::<ZoneMove>().filter(|_| self.current.stage == Stage::Left && request.is_open())?;
        let ((declared, _), arrived) = (self.led(work), &self.current.zones.destination);
        let settled = move |known: HostnameRecords| HostnameRecords { declared: Box::new(declared.clone()), publication: known.publication.carried(arrived), ..known };
        let is_named = move |record: &&mut Record<Infrastructure>| HostnameRecords::of(record).is_some_and(|known| known.declared.id() == declared.id());
        Some(move |state: &mut Snapshot| {
            for record in state.operations.values_mut().filter(is_named) {
                if let Some(Receipt::Route(known)) = record.latest.as_mut().and_then(|open| open.receipt.as_mut()) {
                    *known = settled(known.clone());
                }
                record.revise_outputs::<Announcement>(settled);
            }
        })
    }
}

impl procedure::Stage<Infrastructure> for ZoneMoveStage {}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Move }

impl Snapshot {
    pub(crate) fn zone_move(&self, zone: &ZoneId) -> Option<(&ZoneMove, &ZoneMoveStage)> { self.zone_moves().find(|(work, _)| work.next.id() == zone) }
    pub(crate) fn zone_moves(&self) -> impl Iterator<Item = (&ZoneMove, &ZoneMoveStage)> {
        self.open_works::<ZoneMove>().filter_map(|(_, request, work)| Some((work, request.receipt_of::<ZoneMove>()?)))
    }
}
