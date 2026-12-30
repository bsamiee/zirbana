use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zirbana::names::{Hostname, Name};
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Segment, ZoneId};
use zirbana_accounts::Observation;
use zirbana_dns::moves::{Move, Stage};
use zirbana_dns::zones::Zone;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};

use super::routes::HostnameRecords;
use super::{Infrastructure, Receipt, Resource, Rewrite, Staged};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ZoneMove {
    pub former: DnsZone,
    pub next: DnsZone,
}

impl ZoneMove {
    pub(crate) const fn led(&self, is_returning: bool) -> (&DnsZone, &DnsZone) { if is_returning { (&self.former, &self.next) } else { (&self.next, &self.former) } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ZoneMoveStage {
    pub is_returning: bool,
    pub current: Move,
    pub settled: BTreeMap<Hostname, zirbana_dns::Publication>,
}

impl ZoneMoveStage {
    pub(crate) const fn home(&self) -> (&Observation<Zone>, Option<&String>) {
        let Move { zones, accounts, .. } = &self.current;
        if self.is_returning { (&zones.destination, accounts.destination.as_ref()) } else { (&zones.source, accounts.source.as_ref()) }
    }

    fn settle(&self, work: &ZoneMove, state: &mut Snapshot) {
        let (declared, _) = work.led(self.is_returning);
        for (host, publication) in &self.settled {
            let settled = |known: &HostnameRecords| HostnameRecords {
                declared: Box::new(declared.clone()),
                account: self.current.accounts.destination.clone(),
                publication: publication.clone(),
                mirror: None,
                ..known.clone()
            };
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

impl Staged for ZoneMoveStage {
    fn stage(&self) -> &'static str {
        match (self.is_returning, self.current.stage) {
            (false, Stage::Staging) => "copying",
            (false, Stage::Delegating { .. }) => "delegating",
            (false, Stage::Draining { .. }) => "draining",
            (false, Stage::Left) => "moved",
            (true, Stage::Staging) => "copying back",
            (true, Stage::Delegating { .. }) => "delegating back",
            (true, Stage::Draining { .. }) => "draining back",
            (true, Stage::Left) => "returned",
        }
    }

    fn exclusion(&self, _: &Name) -> Option<String> { None }

    fn effect<'request>(&'request self, _: &'request Address, request: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut Snapshot) + 'request>> {
        let work = ZoneMove::work(&request.work).filter(|_| self.current.stage == Stage::Left && request.outcome.is_none())?;
        Some(Box::new(move |state| self.settle(work, state)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn zone_move(&self, zone: &ZoneId) -> Option<(&ZoneMove, ZoneMoveStage)> { moved(self.record(&Address::from(zone).operation())?) }

    pub(crate) fn zone_moves(&self) -> impl Iterator<Item = (&ZoneMove, ZoneMoveStage)> { self.operations.values().filter_map(moved) }
}

fn moved(record: &Record<Infrastructure>) -> Option<(&ZoneMove, ZoneMoveStage)> {
    let open = record.open()?;
    Some((ZoneMove::work(&open.work)?, ZoneMove::receipt(open.receipt.as_ref()?)?.clone()))
}
