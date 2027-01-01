use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::future::{OptionFuture, join_all};
use zirbana::environment::Environment;
use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, ZoneId};
use zirbana_accounts::Observation;
use zirbana_dns::moves::{self, Copies, Move, MoveClient};
use zirbana_dns::zones::Zone;
use zirbana_dns::{Progress, ZoneClient};
use zirbana_provisioning::errors::StepError;
use zirbana_provisioning::execution::Step;
use zirbana_state::Scope;

use super::Entrances;
use super::dns::{TURN, address, declared};
use crate::DeploymentError;
use crate::errors::refused;
use crate::notes::Note;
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
            let home = stage.current.home();
            let present = self.accounts.recorded_zone(&work.former, &home.identity.id, home.observed.account.as_deref()).await?;
            present.ok_or_else(|| gone(declared.id(), home))?;
            let zone = self.mover(work, None).await?.publisher(&stage.current);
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

    pub(crate) async fn obstacles_of_moves(&self, state: &Snapshot) -> Vec<Note> {
        let due = declared(self.environment).into_values().filter(|(zone, _)| state.zone_move(zone.id()).is_none());
        let reviewing = due.filter_map(|(zone, _)| Some((zone, state.at_former_supplier(zone)?))).map(async |(zone, known)| {
            let refusals = async {
                let (former, next) = (known.authority(&self.accounts).await?, self.accounts.zone_client(zone).await?);
                let former = former.ok_or_else(|| gone(zone.id(), &known.publication.zone))?.zone;
                Ok::<_, DeploymentError>(if next.is(former.zone()) { Vec::new() } else { former.move_refusals(next.managed()?).await? })
            };
            let obstacles = refusals.await.map_or_else(|unread| vec![unread.to_string()], |refusals| refusals.iter().map(ToString::to_string).collect());
            (!obstacles.is_empty()).then(|| Note::ZoneObstacles { zone: zone.id().into(), obstacles })
        });
        join_all(reviewing).await.into_iter().flatten().collect()
    }

    async fn mover(&self, ZoneMove { former, next }: &ZoneMove, parent: Option<ZoneClient>) -> Result<MoveClient, DeploymentError> {
        let supplier = async |zone: &DnsZone| self.accounts.zone_provider(zone).await?.ok_or_else(|| refused(&zone.id().into(), "is served outside the selected providers"));
        Ok(MoveClient::new(Copies { source: supplier(former).await?, destination: supplier(next).await? }, parent)?)
    }

    fn enclosing(&self, zone: &ZoneId) -> Option<&DnsZone> {
        let domain: &str = zone.domain().as_ref();
        let mut above = iter::successors(domain.split_once('.'), |(_, above)| above.split_once('.')).map(|(_, above)| above);
        above.find_map(|above| self.environment.zones().map(|(_, parent)| parent).find(|parent| parent.managed().is_some() && AsRef::<str>::as_ref(parent.id().domain()) == above))
    }
}

impl Snapshot {
    pub(crate) fn moving_zones<'state>(&'state self, environment: &'state Environment) -> impl Iterator<Item = &'state DnsZone> {
        let former = environment.zones().filter_map(move |(_, declared)| Some(&*self.at_former_supplier(declared)?.declared));
        self.zone_moves().flat_map(|(work, _)| [&work.former, &work.next]).chain(former)
    }

    pub(super) fn is_moving(&self, declared: &DnsZone) -> bool { self.zone_move(declared.id()).is_some() || self.at_former_supplier(declared).is_some() }

    pub(super) fn named_in(&self, zone: &ZoneId) -> impl Iterator<Item = (&Hostname, &HostnameRecords)> { self.names().filter(move |(_, known)| known.declared.id() == zone) }
    fn at_former_supplier(&self, declared: &DnsZone) -> Option<&HostnameRecords> { self.named_in(declared.id()).map(|(_, known)| known).find(|known| is_elsewhere(&known.declared, declared)) }
    fn move_scope(&self, zone: &ZoneId) -> BTreeSet<Address> { iter::chain([Address::from(zone).operation()], self.named_in(zone).map(|(host, _)| address(host).operation())).collect() }
}

pub(super) fn is_elsewhere(known: &DnsZone, declared: &DnsZone) -> bool {
    let id = |zone: &DnsZone| zone.managed().and_then(|(origin, _)| origin.id().map(str::to_owned));
    let is_named_apart = id(known).zip(id(declared)).is_some_and(|(known, declared)| known != declared);
    known.provider_scope().zip(declared.provider_scope()).is_some_and(|(known, declared)| is_named_apart || !known.shares_place(declared))
}

fn gone(zone: &ZoneId, Observation { observed: home, .. }: &Observation<Zone>) -> DeploymentError {
    refused(&zone.into(), format!("has its records in {home}, which is gone at its supplier. They change again once the zone has left there"))
}

// --- [TRANSITIONS]

impl Entrances<'_> {
    pub(super) async fn move_zone(&self, host: &Hostname, declared: &DnsZone, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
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
        let advance = async |stage: ZoneMoveStage| work.advance(self.mover(&work, parent.clone()).await?, declared, stage).await;
        match self.proceed(&Address::from(declared.id()).operation(), &work, first, patience, TURN, advance).await {
            Err(waiting) if waiting.awaited().is_some() => Ok(Some(waiting.to_string())),
            led => led.map(|()| None),
        }
    }

    async fn begin_move(&self, state: &Snapshot, declared: &DnsZone) -> Result<Option<(ZoneMove, ZoneMoveStage)>, DeploymentError> {
        if let Some((work, stage)) = state.zone_move(declared.id()) {
            return Ok(Some((work.clone(), stage.clone())));
        }
        let Some(known) = state.at_former_supplier(declared) else { return Ok(None) };
        let next = self.accounts.zone_client(declared).await?;
        if next.is(&known.publication.zone) {
            return Ok(None);
        }
        let former = known.authority(&self.accounts).await?.ok_or_else(|| gone(declared.id(), &known.publication.zone))?.zone;
        let stage = ZoneMoveStage { current: Move::new(&former, &next)?.into() };
        Ok(Some((ZoneMove { former: DnsZone::clone(&known.declared), next: declared.clone() }, stage)))
    }
}

impl ZoneMove {
    async fn advance(&self, client: MoveClient, declared: &DnsZone, stage: ZoneMoveStage) -> Result<(ZoneMoveStage, Progress), DeploymentError> {
        if stage.current.stage == moves::Stage::Left {
            return Ok((stage, Progress::Done));
        }
        let (leads_to, other) = stage.led(self);
        let (current, progress) = if is_elsewhere(leads_to, declared) {
            (!is_elsewhere(other, declared)).ok_or_else(|| refused(&declared.id().into(), "is on its way between two other suppliers. Declare one of them until it has arrived there"))?;
            (client.withdraw(*stage.current).await?, Progress::Stage)
        } else {
            client.advance(*stage.current).await?
        };
        Ok((ZoneMoveStage { current: current.into() }, progress))
    }
}

// --- [DUTIES]

impl Operator<'_> {
    pub(crate) async fn advance_zone_moves(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        if state.is_stopped() {
            return Ok(());
        }
        let leading = state.zone_moves().map(async |(work, stage)| {
            let (zone, _) = stage.led(work);
            let leading = self.claimed(Scope::write(state.move_scope(zone.id())), format!("lead the move of {}", zone.id()), async |claimed| Box::pin(claimed.lead_zone(zone, Duration::ZERO)).await);
            Box::pin(leading).await.map(drop).map_err(|error| error.at(Address::from(zone.id())))
        });
        DeploymentError::in_turn(leading).await
    }
}
