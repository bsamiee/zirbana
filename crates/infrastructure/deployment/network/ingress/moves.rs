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
use zirbana_dns::records::RecordSet;
use zirbana_dns::zones::Zone;
use zirbana_dns::{DnsError, Progress, Publication, Stage, ZoneClient};
use zirbana_provisioning::errors::{Pending, StepError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_state::Scope;

use super::Entrances;
use super::dns::{address, opened, perform};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::providers::Place;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::work::Infrastructure;
use crate::state::work::routes::HostnameRecords;
use crate::state::work::zones::{ZoneMove, ZoneMoveStage};
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [AUTHORITIES]

pub(crate) enum Turn {
    Stage,
    Wait { after: Option<Duration>, reason: DnsError },
    Served,
}

impl Turn {
    fn of(progress: Progress) -> (Publication, Self) {
        match progress {
            Progress::Stage(publication) => (publication, Self::Stage),
            Progress::Wait { publication, after, reason } => (publication, Self::Wait { after, reason }),
            Progress::Served(publication) => (publication, Self::Served),
        }
    }

    fn with(self, other: Self) -> Self {
        match (self, other) {
            (Self::Stage, _) | (_, Self::Stage) => Self::Stage,
            (waiting @ Self::Wait { .. }, _) | (_, waiting @ Self::Wait { .. }) => waiting,
            (Self::Served, Self::Served) => Self::Served,
        }
    }
}

pub(crate) struct Authority {
    pub declared: DnsZone,
    pub zone: ZoneClient,
    moving: Option<(MoveClient, Move)>,
}

impl Authority {
    pub(crate) async fn open(accounts: &Accounts, state: &Snapshot, declared: &DnsZone) -> Result<Self, DeploymentError> {
        let Some((work, stage)) = state.zone_move(declared.id()) else {
            let zone = accounts.zone_client(declared).await?;
            return match state.at_former_supplier(declared).filter(|known| !zone.is(&known.publication.zone)) {
                Some(known) => Self::recorded(accounts, known).await?.ok_or_else(|| gone(declared.id(), &known.publication.zone)),
                None => Ok(Self { declared: declared.clone(), zone, moving: None }),
            };
        };
        let (home, account) = stage.home();
        let zone = opened(accounts, &work.former, &home.identity.id, account.map(String::as_str)).await?.ok_or_else(|| gone(declared.id(), home))?;
        let client = client(accounts, work, stage.is_returning, None).await?;
        Ok(Self { declared: work.former.clone(), zone, moving: Some((client, stage.current)) })
    }

    pub(super) async fn of(accounts: &Accounts, state: &Snapshot, known: &HostnameRecords) -> Result<Option<Self>, DeploymentError> {
        match state.zone_move(known.declared.id()) {
            Some(_) => Self::open(accounts, state, &known.declared).await.map(Some),
            None => Self::recorded(accounts, known).await,
        }
    }

    async fn recorded(accounts: &Accounts, HostnameRecords { declared, account, publication, .. }: &HostnameRecords) -> Result<Option<Self>, DeploymentError> {
        let zone = opened(accounts, declared, &publication.zone.identity.id, account.as_deref()).await?;
        Ok(zone.map(|zone| Self { declared: DnsZone::clone(declared), zone, moving: None }))
    }

    pub(super) fn revised(&self, (publication, mirror): (Publication, Option<Publication>), records: BTreeSet<RecordSet>) -> Result<(Publication, Option<Publication>), DnsError> {
        let Some((client, current)) = &self.moving else { return Ok((self.own(publication, mirror).revised(records), None)) };
        let copies = copies(client, current, &publication, mirror)?;
        Ok(paired(current, &publication, client.revised(&copies, &records.into_iter().collect::<Vec<_>>())))
    }

    pub(crate) async fn advance(&self, (publication, mirror): (Publication, Option<Publication>)) -> Result<((Publication, Option<Publication>), Turn), DnsError> {
        let Some((client, current)) = &self.moving else {
            let (publication, turn) = Turn::of(self.zone.advance(&self.own(publication, mirror)).await?);
            return Ok(((publication, None), turn));
        };
        let advanced = client.advance_publications(&copies(client, current, &publication, mirror)?).await;
        let Copies { source: (source, left), destination: (destination, right) } = advanced.transpose()?.map(Turn::of);
        Ok((paired(current, &publication, Copies { source, destination }), left.with(right)))
    }

    fn own(&self, publication: Publication, mirror: Option<Publication>) -> Publication { mirror.filter(|mirror| self.zone.is(&mirror.zone)).unwrap_or(publication) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COPIES]

fn is_at_source(current: &Move, publication: &Publication) -> bool {
    let (own, source) = (&publication.zone, &current.zones.source);
    (own.observed.provider, &own.identity) == (source.observed.provider, &source.identity)
}

fn copies(client: &MoveClient, current: &Move, publication: &Publication, mirror: Option<Publication>) -> Result<Copies<Publication>, DnsError> {
    let Copies { source, destination } = client.copied(current, publication)?;
    Ok(if is_at_source(current, publication) { Copies { source, destination: mirror.unwrap_or(destination) } } else { Copies { source: mirror.unwrap_or(source), destination } })
}

fn paired(current: &Move, publication: &Publication, Copies { source, destination }: Copies<Publication>) -> (Publication, Option<Publication>) {
    if is_at_source(current, publication) { (source, Some(destination)) } else { (destination, Some(source)) }
}

// --- [SUPPLIERS]

fn gone(zone: &ZoneId, Observation { observed: home, .. }: &Observation<Zone>) -> DeploymentError {
    refused(&zone.into(), format!("has its records in {home}, which is gone at its supplier. They change again once the zone has left there"))
}

pub(super) fn is_elsewhere(known: &DnsZone, declared: &DnsZone) -> bool {
    let id = |zone: &DnsZone| zone.managed().and_then(|(origin, _)| origin.id().map(str::to_owned));
    let is_named_apart = id(known).zip(id(declared)).is_some_and(|(known, declared)| known != declared);
    let is_placed_apart = Place::of_zone(known) != Place::of_zone(declared) || known.credential_scope() != declared.credential_scope();
    known.managed().is_some() && declared.managed().is_some() && (is_named_apart || is_placed_apart)
}

async fn client(accounts: &Accounts, work: &ZoneMove, is_returning: bool, parent: Option<ZoneClient>) -> Result<MoveClient, DeploymentError> {
    let supplier = async |zone: &DnsZone| accounts.zone_provider(zone).await?.ok_or_else(|| refused(&zone.id().into(), "is served outside the selected providers"));
    let client = MoveClient::new(Copies { source: supplier(&work.former).await?, destination: supplier(&work.next).await? }, parent)?;
    Ok(if is_returning { client.reversed() } else { client })
}

fn enclosing<'environment>(environment: &'environment Environment, zone: &ZoneId) -> Option<&'environment DnsZone> {
    let domain: &str = zone.domain().as_ref();
    let labels = |parent: &DnsZone| {
        let outer: &str = parent.id().domain().as_ref();
        domain.strip_suffix(outer).filter(|labels| labels.ends_with('.')).map(str::len)
    };
    let enclosing = environment.zones().map(|(_, parent)| parent).filter(|parent| parent.managed().is_some());
    enclosing.filter_map(|parent| Some((labels(parent)?, parent))).min_by_key(|(labels, _)| *labels).map(|(_, parent)| parent)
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
        let leading = self.operating_on(state.move_scope(declared.id()), async |claim| {
            let state = claim.current().await?;
            let leading = OptionFuture::from(is_due(&state).then(|| Box::pin(self.lead_zone(claim, declared, patience))));
            step.unless_drained(leading).await?.transpose()
        });
        let waiting = Box::pin(leading).await?.flatten();
        waiting.into_iter().for_each(|reason| tracing::warn!(zone = %declared.id(), reason, "it moves to its new supplier, and both copies answer until it has"));
        Ok(())
    }

    async fn lead_zone(&self, claim: &Claim, declared: &DnsZone, patience: Duration) -> Result<Option<String>, DeploymentError> {
        let (accounts, state) = (self.connections.operator.supplier_accounts().await?, claim.current().await?);
        let Some((work, first)) = begun(accounts, &state, declared).await? else { return Ok(None) };
        let parent = OptionFuture::from(enclosing(self.connections.environment, declared.id()).map(|zone| accounts.zone_client(zone))).await.transpose()?;
        let names = state.named_in(declared.id()).filter(|(host, _)| claim.writes(&address(host).operation())).collect::<BTreeMap<_, _>>();
        let advance = async |stage: ZoneMoveStage| {
            let client = client(accounts, &work, stage.is_returning, parent.clone()).await?;
            advance(client, (&work, declared), stage, &names).await
        };
        match perform((claim, &Address::from(declared.id()).operation()), (&work, first), patience, advance).await {
            Err(waiting) if matches!(waiting.pending(), Some(Pending::Awaiting(_))) => Ok(Some(Report::new(waiting).to_string())),
            led => led.map(|_| None),
        }
    }
}

async fn begun(accounts: &Accounts, state: &Snapshot, declared: &DnsZone) -> Result<Option<(ZoneMove, ZoneMoveStage)>, DeploymentError> {
    if let Some((work, stage)) = state.zone_move(declared.id()) {
        return Ok(Some((work.clone(), stage)));
    }
    let Some(known) = state.at_former_supplier(declared) else { return Ok(None) };
    let next = accounts.zone_client(declared).await?;
    if next.is(&known.publication.zone) {
        return Ok(None);
    }
    let Authority { zone, .. } = Authority::recorded(accounts, known).await?.ok_or_else(|| gone(declared.id(), &known.publication.zone))?;
    let stage = ZoneMoveStage { is_returning: false, current: Move::new(&zone, &next).await?, settled: BTreeMap::new() };
    Ok(Some((ZoneMove { former: DnsZone::clone(&known.declared), next: declared.clone() }, stage)))
}

async fn advance(
    client: MoveClient,
    (work, declared): (&ZoneMove, &DnsZone),
    stage: ZoneMoveStage,
    names: &BTreeMap<&Hostname, &HostnameRecords>,
) -> Result<Next<ZoneMoveStage, ZoneMoveStage>, DeploymentError> {
    let (leads_to, other) = work.led(stage.is_returning);
    if stage.current.stage == moves::Stage::Left {
        return Ok(Next::Complete(stage));
    }
    if is_elsewhere(leads_to, declared) {
        (!is_elsewhere(other, declared)).ok_or_else(|| refused(&declared.id().into(), "is on its way between two other suppliers. Declare one of them until it has arrived there"))?;
        let turned = client.withdraw(stage.current.clone()).await?;
        let current = turned.unwrap_or_else(|| {
            let Move { zones, accounts, .. } = &stage.current;
            let zones = Copies { source: zones.destination.clone(), destination: zones.source.clone() };
            let accounts = Copies { source: accounts.destination.clone(), destination: accounts.source.clone() };
            Move { zones, accounts, stage: moves::Stage::Left, ..stage.current.clone() }
        });
        let settled = settled(&client.reversed(), &current, names)?;
        return Ok(Next::Stage(ZoneMoveStage { is_returning: !stage.is_returning, current, settled }));
    }
    Ok(match client.advance(&stage.current).await? {
        moves::Progress::Stage(current) => Next::Stage(ZoneMoveStage { current, ..stage }),
        moves::Progress::Left(current) => {
            let settled = settled(&client, &current, names)?;
            Next::Stage(ZoneMoveStage { current, settled, ..stage })
        }
        moves::Progress::Wait { record: current, after, reason, is_blocked } => {
            let until = if is_blocked { Until::Action } else { Until::After(after) };
            Next::Wait { stage: ZoneMoveStage { current, ..stage }, until, reason: Report::new(reason).to_string() }
        }
    })
}

fn settled(client: &MoveClient, current: &Move, names: &BTreeMap<&Hostname, &HostnameRecords>) -> Result<BTreeMap<Hostname, Publication>, DnsError> {
    let arrived = names.iter().filter(|_| current.stage == moves::Stage::Left).map(|(&host, known)| {
        let Copies { destination, .. } = copies(client, current, &known.publication, known.mirror.clone())?;
        let is_copied = matches!(&destination.stage, Stage::Unsent { former } if *former == destination.records);
        Ok((host.clone(), if is_copied { Publication { stage: Stage::Served, ..destination } } else { destination }))
    });
    arrived.collect()
}

// --- [DUTY]

pub(super) async fn tick(run: &Run, operator: &Operator<'_>, named: &Environment) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    if state.is_stopped() {
        return Ok(());
    }
    let connections = operator.connections(named);
    let led = stream::iter(state.zone_moves()).then(async |(work, stage)| {
        let (zone, _) = work.led(stage.is_returning);
        let leading = operator.claimed(run, Scope::write(state.move_scope(zone.id())), format!("lead the move of {}", zone.id()), async |claim| {
            Box::pin(Entrances::new(&connections, claim).lead_zone(claim, zone, Duration::ZERO)).await
        });
        Box::pin(leading).await.err().map(|error| error.at(Address::from(zone.id())))
    });
    DeploymentError::all(led.collect::<Vec<_>>().await.into_iter().flatten())
}
