use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use zirbana::environment::Environment;
use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, ZoneId};
use zirbana_accounts::Observation;
use zirbana_dns::moves::{self, Copies, Move, MoveClient};
use zirbana_dns::zones::Zone;
use zirbana_dns::{DnsError, Progress, ZoneClient};
use zirbana_provisioning::errors::{Pending, StepError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_state::Scope;

use super::Entrances;
use super::dns::{TURN, address};
use crate::DeploymentError;
use crate::errors::refused;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::routes::HostnameRecords;
use crate::state::work::zones::{ZoneMove, ZoneMoveStage};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Authority {
    pub declared: DnsZone,
    pub zone: ZoneClient,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [AUTHORITIES]

impl Operator<'_> {
    pub(crate) async fn zone_authority(&self, state: &Snapshot, declared: &DnsZone) -> Result<Authority, DeploymentError> {
        if let Some((work, stage)) = state.zone_move(declared.id()) {
            let home = stage.home();
            let present = self.accounts.recorded_zone(&work.former, &home.identity.id, home.observed.account.as_deref()).await?;
            present.ok_or_else(|| gone(declared.id(), home))?;
            let zone = self.mover(work, stage.is_returning, None).await?.publisher(&stage.current, home)?;
            return Ok(Authority { declared: work.former.clone(), zone });
        }
        let zone = self.accounts.zone_client(declared).await?;
        match state.at_former_supplier(declared).filter(|known| !zone.is(&known.publication.zone)) {
            Some(known) => known.authority(&self.accounts).await?.ok_or_else(|| gone(declared.id(), &known.publication.zone)),
            None => Ok(Authority { declared: declared.clone(), zone }),
        }
    }

    pub(super) async fn recorded_authority(&self, state: &Snapshot, known: &HostnameRecords) -> Result<Option<Authority>, DeploymentError> {
        match state.zone_move(known.declared.id()) {
            Some(_) => self.zone_authority(state, &known.declared).await.map(Some),
            None => known.authority(&self.accounts).await,
        }
    }

    async fn mover(&self, work: &ZoneMove, is_returning: bool, parent: Option<ZoneClient>) -> Result<MoveClient, DeploymentError> {
        let supplier = async |zone: &DnsZone| self.accounts.zone_provider(zone).await?.ok_or_else(|| refused(&zone.id().into(), "is served outside the selected providers"));
        let (next, former) = work.led(is_returning);
        Ok(MoveClient::new(Copies { source: supplier(former).await?, destination: supplier(next).await? }, parent)?)
    }

    fn enclosing(&self, zone: &ZoneId) -> Option<&DnsZone> {
        let domain: &str = zone.domain().as_ref();
        let labels = |parent: &DnsZone| {
            let outer: &str = parent.id().domain().as_ref();
            domain.strip_suffix(outer).filter(|labels| labels.ends_with('.')).map(str::len)
        };
        let enclosing = self.environment.zones().map(|(_, parent)| parent).filter(|parent| parent.managed().is_some());
        enclosing.filter_map(|parent| Some((labels(parent)?, parent))).min_by_key(|(labels, _)| *labels).map(|(_, parent)| parent)
    }
}

fn gone(zone: &ZoneId, Observation { observed: home, .. }: &Observation<Zone>) -> DeploymentError {
    refused(&zone.into(), format!("has its records in {home}, which is gone at its supplier. They change again once the zone has left there"))
}

pub(super) fn is_elsewhere(known: &DnsZone, declared: &DnsZone) -> bool {
    let id = |zone: &DnsZone| zone.managed().and_then(|(origin, _)| origin.id().map(str::to_owned));
    let is_named_apart = id(known).zip(id(declared)).is_some_and(|(known, declared)| known != declared);
    known.managed().is_some() && declared.managed().is_some() && (is_named_apart || known.provider_scope() != declared.provider_scope())
}

impl Snapshot {
    fn named_in(&self, zone: &ZoneId) -> impl Iterator<Item = (&Hostname, &HostnameRecords)> { self.names().filter(move |(_, known)| known.declared.id() == zone) }

    fn at_former_supplier(&self, declared: &DnsZone) -> Option<&HostnameRecords> { self.named_in(declared.id()).map(|(_, known)| known).find(|known| is_elsewhere(&known.declared, declared)) }

    pub(super) fn is_moving(&self, declared: &DnsZone) -> bool { self.zone_move(declared.id()).is_some() || self.at_former_supplier(declared).is_some() }

    pub(crate) fn moving_zones<'state>(&'state self, environment: &'state Environment) -> impl Iterator<Item = &'state DnsZone> {
        let former = environment.zones().filter_map(move |(_, declared)| Some(&*self.at_former_supplier(declared)?.declared));
        self.zone_moves().flat_map(|(work, _)| [&work.former, &work.next]).chain(former)
    }

    fn move_scope(&self, zone: &ZoneId) -> BTreeSet<Address> { iter::chain([Address::from(zone).operation()], self.named_in(zone).map(|(host, _)| address(host).operation())).collect() }
}

// --- [MOVES]

impl Entrances<'_> {
    pub(super) async fn move_zone(&self, host: &Hostname, declared: &DnsZone, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let beside = self.routed().filter(|routed| routed.is_published() && routed.zone.id() == declared.id());
        let is_first = beside.map(|routed| &routed.hostname).min() == Some(host);
        let is_due = |state: &Snapshot| state.zone_move(declared.id()).map_or_else(|| state.at_former_supplier(declared).is_some(), |_| is_first);
        let state = self.claim.current().await?;
        if !is_due(&state) {
            return Ok(());
        }
        let patience = TURN.min(step.remaining()? / 2);
        let leading = self.beside(state.move_scope(declared.id()), async |claimed| {
            let state = claimed.claim.current().await?;
            let leading = OptionFuture::from(is_due(&state).then(|| Box::pin(claimed.lead_zone(declared, patience))));
            step.unless_drained(leading).await?.transpose()
        });
        let waiting = Box::pin(leading).await?.flatten();
        waiting.into_iter().for_each(|reason| tracing::warn!(zone = %declared.id(), reason, "it moves to its new supplier, and both copies answer until it has"));
        Ok(())
    }
}

impl Claimed<'_> {
    async fn lead_zone(&self, declared: &DnsZone, patience: Duration) -> Result<Option<String>, DeploymentError> {
        let state = self.claim.current().await?;
        let Some((work, first)) = self.begin_move(&state, declared).await? else { return Ok(None) };
        let parent = OptionFuture::from(self.enclosing(declared.id()).map(|zone| self.accounts.zone_client(zone))).await.transpose()?;
        let names = state.named_in(declared.id()).filter(|(host, _)| self.claim.writes(&address(host).operation())).collect::<BTreeMap<_, _>>();
        let advance = async |stage: ZoneMoveStage| work.advance(self.mover(&work, stage.is_returning, parent.clone()).await?, declared, stage, &names).await;
        match self.proceed(&Address::from(declared.id()).operation(), &work, first, patience, advance).await {
            Err(waiting) if matches!(waiting.pending(), Some(Pending::Awaiting(_))) => Ok(Some(Report::new(waiting).to_string())),
            led => led.map(|()| None),
        }
    }

    async fn begin_move(&self, state: &Snapshot, declared: &DnsZone) -> Result<Option<(ZoneMove, ZoneMoveStage)>, DeploymentError> {
        if let Some((work, stage)) = state.zone_move(declared.id()) {
            return Ok(Some((work.clone(), stage)));
        }
        let Some(known) = state.at_former_supplier(declared) else { return Ok(None) };
        let next = self.accounts.zone_client(declared).await?;
        if next.is(&known.publication.zone) {
            return Ok(None);
        }
        let former = known.authority(&self.accounts).await?.ok_or_else(|| gone(declared.id(), &known.publication.zone))?.zone;
        let stage = ZoneMoveStage { is_returning: false, current: Move::new(&former, &next)?.into(), settled: BTreeMap::new() };
        Ok(Some((ZoneMove { former: DnsZone::clone(&known.declared), next: declared.clone() }, stage)))
    }
}

impl ZoneMove {
    async fn advance(
        &self,
        client: MoveClient,
        declared: &DnsZone,
        stage: ZoneMoveStage,
        names: &BTreeMap<&Hostname, &HostnameRecords>,
    ) -> Result<Next<ZoneMoveStage, ZoneMoveStage>, DeploymentError> {
        let (leads_to, other) = self.led(stage.is_returning);
        let settled = |client: &MoveClient, current: &Move| {
            let arriving = names.iter().filter(|_| current.stage == moves::Stage::Left);
            arriving.map(|(&host, known)| Ok((host.clone(), client.arrived(current, &known.publication)?))).collect::<Result<BTreeMap<_, _>, DnsError>>()
        };
        if stage.current.stage == moves::Stage::Left {
            return Ok(Next::Complete(stage));
        }
        if is_elsewhere(leads_to, declared) {
            (!is_elsewhere(other, declared)).ok_or_else(|| refused(&declared.id().into(), "is on its way between two other suppliers. Declare one of them until it has arrived there"))?;
            let current = client.withdraw(*stage.current).await?;
            let settled = settled(&client.reversed(), &current)?;
            return Ok(Next::Stage(ZoneMoveStage { is_returning: !stage.is_returning, current: current.into(), settled }));
        }
        let (current, progress) = client.advance(*stage.current).await?;
        let settled = settled(&client, &current)?;
        let stage = ZoneMoveStage { current: current.into(), settled, ..stage };
        Ok(match progress {
            Progress::Stage | Progress::Done => Next::Stage(stage),
            Progress::Wait { after, reason, is_blocked } => {
                let until = if is_blocked { Until::Action } else { Until::After(after.map_or(TURN, |left| left.min(TURN))) };
                Next::Wait { stage, until, reason: Report::new(reason).to_string() }
            }
        })
    }
}

// --- [DUTY]

impl Operator<'_> {
    pub(super) async fn advance_zone_moves(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        if state.is_stopped() {
            return Ok(());
        }
        let led = stream::iter(state.zone_moves()).then(async |(work, stage)| {
            let (zone, _) = work.led(stage.is_returning);
            let leading = self.claimed(Scope::write(state.move_scope(zone.id())), format!("lead the move of {}", zone.id()), async |claimed| Box::pin(claimed.lead_zone(zone, Duration::ZERO)).await);
            Box::pin(leading).await.err().map(|error| error.at(Address::from(zone.id())))
        });
        DeploymentError::all(led.collect::<Vec<_>>().await.into_iter().flatten())
    }
}
