use std::collections::BTreeMap;

use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Segment, ZoneId};
use zirbana_accounts::Observation;
use zirbana_dns::moves::{Move, Stage};
use zirbana_dns::zones::Zone;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};

use super::routes::HostnameRecords;
use super::{Infrastructure, Receipt, stored};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[stored]
pub struct ZoneMove {
    pub former: DnsZone,
    pub next: DnsZone,
}

impl ZoneMove {
    pub(crate) const fn led(&self, is_returning: bool) -> (&DnsZone, &DnsZone) { if is_returning { (&self.former, &self.next) } else { (&self.next, &self.former) } }
}

#[stored]
pub struct ZoneMoveStage {
    pub is_returning: bool = false,
    pub current: Box<Move>,
    pub settled: BTreeMap<Hostname, zirbana_dns::Publication> = BTreeMap::new(),
}

impl ZoneMoveStage {
    pub(crate) const fn home(&self) -> &Observation<Zone> { if self.is_returning { &self.current.zones.destination } else { &self.current.zones.source } }

    fn settle(&self, work: &ZoneMove, state: &mut Snapshot) {
        let (declared, _) = work.led(self.is_returning);
        for (host, publication) in &self.settled {
            let settled = |known: &HostnameRecords| HostnameRecords { declared: Box::new(declared.clone()), publication: publication.clone(), ..known.clone() };
            let Some(record) = state.operations.get_mut(&Address::from(Segment::Route(host.clone()))) else { continue };
            if let Some(Receipt::Route(known)) = record.latest.as_mut().and_then(|open| open.receipt.as_mut()) {
                *known = settled(known);
            }
            if let Some(Outputs { values: super::Outputs::Route(known), .. }) = record.outputs_mut() {
                *known = settled(known);
            }
        }
    }
}

impl ZoneMoveStage {
    pub(super) const fn stage(&self) -> &'static str {
        match (self.is_returning, self.current.stage) {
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
        let work = request.work_of::<ZoneMove>().filter(|_| self.current.stage == Stage::Left && request.outcome.is_none());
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
