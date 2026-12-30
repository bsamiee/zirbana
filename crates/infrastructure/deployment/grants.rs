use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::{self, BoxStream};
use object_store::path::Path;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Kind, RecordedAddress};
use zirbana::resource::connection::Property;
use zirbana::values::View;
use zirbana_reachability::networks::Host;
use zirbana_state::exchange::{Announcement, Borrowing, ContractId, Grant, Home, Lease, Ledger, Lending, Offer, Participant, Reading, Receipt, Stage, Task, Use};
use zirbana_state::{Partition, Scope, StateFailure};

use self::imports::{Absence, demands, identified};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::host::Run;
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::releases::rollback;
use crate::state::grants::{Backends, Content, Supply, ends_with_its_program};
use crate::state::{Claim, Snapshot, state_key, stored};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod access;
pub(crate) mod imports;
mod logins;
mod supplies;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
enum Exchanged {
    #[default]
    Unused,
    Unread(Arc<DeploymentError>),
    Read {
        participant: Participant<Backends>,
        reading: Reading<Backends>,
    },
    Announced {
        participant: Participant<Backends>,
        announcement: Announcement<Backends>,
    },
}

impl Exchanged {
    fn unread(failure: impl Into<DeploymentError>) -> Self { Self::Unread(Arc::new(failure.into())) }

    async fn announcing(participant: Participant<Backends>, borrowing: &Borrowing<Backends>) -> Self {
        match participant.begin(borrowing).await {
            Ok(announcement) => Self::Announced { participant, announcement },
            Err(failure) => Self::unread(failure),
        }
    }

    const fn participant(&self) -> Option<&Participant<Backends>> {
        match self {
            Self::Unused | Self::Unread(_) => None,
            Self::Read { participant, .. } | Self::Announced { participant, .. } => Some(participant),
        }
    }

    fn own(&self) -> Option<&EnvironmentAddress> { self.participant().map(|participant| &participant.environment) }

    fn reading(&self) -> Result<&Reading<Backends>, Absence> {
        match self {
            Self::Unused => Err(Absence::Ungranted),
            Self::Unread(failure) => Err(Absence::Unread { reason: Report::new(failure).to_string() }),
            Self::Read { reading, .. } => Ok(reading),
            Self::Announced { announcement, .. } => Ok(announcement),
        }
    }

    fn announcement(&self) -> Result<&Announcement<Backends>, Absence> {
        match self {
            Self::Unused | Self::Read { .. } => Err(Absence::Ungranted),
            Self::Unread(failure) => Err(Absence::Unread { reason: Report::new(failure).to_string() }),
            Self::Announced { announcement, .. } => Ok(announcement),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Grants {
    exchange: Exchanged,
    demands: BTreeMap<Address, BTreeMap<RecordedAddress, BTreeSet<Property>>>,
    hosts: BTreeMap<ComputeTarget, Host<String>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    hosts: BTreeMap<ComputeTarget, Option<Host<String>>>,
    lending: Lending<Backends>,
    borrowing: Borrowing<Backends>,
}

impl Declaration {
    #[must_use]
    pub(crate) fn without(self, is_leaving: impl Fn(&Address) -> bool) -> Self {
        let offers = self.lending.offers.into_iter().filter(|offer| !is_leaving(&offer.object)).collect();
        Self { lending: Lending { offers, ..self.lending }, ..self }
    }

    pub(crate) fn stranded(&self, grants: &BTreeMap<Address, Grant<Backends>>) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
        let is_reached = |object: &Address| self.lending.homes.get(object).is_some_and(|home| home.supply.is_some());
        borrowers(grants).into_iter().filter(|(object, _)| ends_with_its_program(object) && !is_reached(object)).collect()
    }
}

impl Grants {
    // --- [OBSERVATION]

    pub(crate) async fn read(operator: &Operator<'_>, state: Option<&Snapshot>) -> Self {
        let Some(named) = operator.environment.filter(|named| !named.preview) else { return Self::default() };
        let demanding = Self { demands: demands(View { document: operator.document, environment: Some(named) }), ..Self::default() };
        let Some(state) = state else { return Self { exchange: Exchanged::unread(DeploymentError::Unresolved("the state of this environment")), ..demanding } };
        let is_concerned = !(demanding.demands.is_empty() && named.grants.is_empty() && state.grants.is_empty() && state.waiting.is_empty() && state.imports().is_empty());
        match participant(operator, named).await {
            Ok(participant) => {
                let reading = participant.read(demanding.producers(state)).await;
                let hosts = reading.hosts(&participant.environment).map_or_default(Clone::clone);
                let is_used = is_concerned || reading.uses().next().is_some();
                Self { exchange: if is_used { Exchanged::Read { participant, reading } } else { Exchanged::Unused }, hosts, ..demanding }
            }
            Err(failure) if is_concerned => Self { exchange: Exchanged::unread(failure), ..demanding },
            Err(_) => demanding,
        }
    }

    fn producers(&self, state: &Snapshot) -> BTreeSet<EnvironmentAddress> {
        let waiting = state.waiting.values().map(|release| &release.imports);
        let demanded = self.demands.values().chain(waiting).flat_map(BTreeMap::keys).chain(state.imports().into_values().flat_map(BTreeMap::keys));
        demanded.map(|contract| contract.producer.clone()).collect()
    }

    pub(crate) fn failure(&self) -> Option<&DeploymentError> { if let Exchanged::Unread(failure) = &self.exchange { Some(failure) } else { None } }

    pub(crate) const fn is_used(&self) -> bool { !matches!(self.exchange, Exchanged::Unused) }

    pub(crate) fn located(self, connectivity: &Connectivity<'_>) -> Self { Self { hosts: self.hosts.into_iter().chain(connectivity.located()).collect(), ..self } }

    pub(crate) async fn observed(&self, state: &Snapshot, Declaration { lending, .. }: &Declaration) -> Result<Ledger<Backends>, StateFailure> {
        match self.exchange.participant() {
            Some(participant) => participant.observe(state.ledger(), lending).await,
            None => Ok(state.ledger()),
        }
    }

    pub(crate) async fn ended(&self, named: &Environment, state: &Snapshot) -> Result<BTreeSet<Address>, StateFailure> {
        let declaration = self.recorded(named, state, Scope::everything());
        let observing = (!state.yielding.is_empty()).then(|| self.observed(state, &declaration));
        let used = OptionFuture::from(observing).await.transpose()?.map_or_default(|ledger| borrowers(&ledger.grants));
        Ok(state.yielding.iter().filter(|(_, objects)| !objects.iter().any(|object| used.contains_key(object))).map(|(owner, _)| owner.clone()).collect())
    }

    // --- [DECLARATION]

    pub(crate) fn declaration(&self, operator: &Operator<'_>, connectivity: &Connectivity<'_>, scope: Scope) -> Declaration {
        let Connectivity { environment, placement, state, .. } = connectivity;
        let declared = environment.machines.iter().map(|machine| (ComputeTarget::from(machine.id.clone()), None));
        let located = connectivity.located().into_iter().map(|(target, host)| (target, Some(host)));
        let planned = self.planned_uses(View { document: operator.document, environment: Some(environment) }, placement);
        let lending = Lending { homes: supplies::homes(connectivity), ..lending(environment, scope.clone()) };
        Declaration { hosts: declared.chain(located).collect(), lending, borrowing: Borrowing { scope, uses: state.announced(planned) } }
    }

    pub(crate) fn recorded(&self, named: &Environment, state: &Snapshot, scope: Scope) -> Declaration {
        let hosts = self.hosts.keys().filter(|target| target.try_as_machine_ref().is_none_or(|machine| state.hosts.contains_key(machine)));
        let objects = named.grants.iter().map(|grant| &grant.from).chain(state.grants.keys()).collect::<BTreeSet<_>>();
        let homes = objects.into_iter().filter_map(|object| {
            let server = match object.kind() {
                Kind::Process | Kind::Container | Kind::Machine => None,
                _ => Some(supplies::recorded(state, object)?),
            };
            let is_here = |generation| state.lent_login(object, generation).is_some_and(|login| login.server == server);
            let published = self.exchange.reading().ok().and_then(|reading| reading.supplies(object).find(|(generation, _)| is_here(*generation)));
            let supply = published.and_then(|(_, supply)| state.resupplied(object, supply));
            Some((object.clone(), Home { server, supply }))
        });
        let awaited = self.awaited().filter(|_| !state.is_stopped());
        Declaration {
            hosts: hosts.map(|target| (target.clone(), None)).collect(),
            lending: Lending { homes: homes.collect(), ..lending(named, scope.clone()) },
            borrowing: Borrowing { scope, uses: state.announced(awaited) },
        }
    }

    pub(crate) fn borrowing_programs(&self) -> impl Iterator<Item = &Address> { self.exchange.reading().into_iter().flat_map(Reading::uses).map(|(program, ..)| program) }

    fn awaited(&self) -> impl Iterator<Item = ((Address, ContractId<EnvironmentAddress>), Use<Backends>)> {
        let is_demanded = |program: &Address, id: &ContractId<EnvironmentAddress>| {
            let mut demanded = self.demands.get(program).into_iter().flat_map(BTreeMap::keys);
            demanded.any(|contract| identified(contract).as_ref() == Some(id))
        };
        let uses = self.exchange.reading().into_iter().flat_map(Reading::uses);
        uses.filter(move |(program, id, used)| !used.holding.is_taken() && is_demanded(program, id)).map(|(program, id, used)| ((program.clone(), id.clone()), used.clone()))
    }

    // --- [DEPLOYMENT]

    pub(crate) async fn observe(&self, claim: &Claim, declaration: &Declaration) -> Result<(), StateFailure> { claim.keep(&self.observed(&claim.state(), declaration).await?).await }

    pub(crate) async fn begin(&self, claim: &Claim, declaration: &Declaration) -> Result<Self, DeploymentError> {
        let Ok(Some(participant)) = self.participant(declaration) else { return Ok(self.clone()) };
        self.observe(claim, declaration).await?;
        Ok(Self { exchange: Exchanged::announcing(participant, &declaration.borrowing).await, ..self.clone() })
    }

    pub(crate) async fn announced(&self, state: &Snapshot) -> Self {
        let Some(participant) = self.exchange.participant() else { return self.clone() };
        let borrowing = Borrowing { scope: Scope::default(), uses: state.announced([]) };
        Self { exchange: Exchanged::announcing(participant.clone(), &borrowing).await, ..self.clone() }
    }

    pub(crate) fn require_receipts(&self, program: &Address, planned: &BTreeMap<RecordedAddress, Receipt>, environment: &Name) -> Result<(), DeploymentError> {
        let received = self.receipts(program);
        planned.iter().find(|(contract, receipt)| received.get(*contract) != Some(*receipt)).map_or(Ok(()), |(contract, _)| {
            Err(DeploymentError::Stale {
                environment: environment.clone(),
                reason: format!("`{}` gives {program} another login or server for `{}` than at the plan", contract.producer, contract.address),
            })
        })
    }

    pub(crate) async fn settle(&self, lender: (&Run, &Operator<'_>, &Environment, &Claim), declaration: &Declaration, issues: bool) -> Vec<DeploymentError> {
        let published = match self.participant(declaration) {
            Ok(Some(participant)) => participant.publish(&declaration.borrowing).await,
            Ok(None) | Err(_) => Ok(()),
        };
        published.err().map(DeploymentError::from).into_iter().chain(self.lend(lender, declaration, |_| issues).await).collect()
    }

    async fn lend(&self, (run, operator, named, claim): (&Run, &Operator<'_>, &Environment, &Claim), declaration: &Declaration, performs: impl Fn(&Task<Backends>) -> bool) -> Vec<DeploymentError> {
        let participant = match self.participant(declaration) {
            Ok(Some(participant)) => participant,
            Ok(None) => return Vec::new(),
            Err(failure) => return vec![failure],
        };
        let perform = async |tasks: Vec<Task<Backends>>| {
            let (performed, failed) = Box::pin(logins::perform(run, operator, named, claim, tasks.into_iter().filter(&performs).collect())).await;
            performed.into_iter().map(Ok).chain(failed.into_iter().map(|(object, error)| Err(error.at(object)))).collect()
        };
        let settled = participant.reconcile(claim.state().ledger(), &declaration.lending, async |ledger: &Ledger<Backends>| Ok(claim.keep(ledger).await?), perform).await;
        settled.map_or_else(|failure| vec![failure], |(_, failures)| failures)
    }

    fn participant(&self, Declaration { hosts, .. }: &Declaration) -> Result<Option<Participant<Backends>>, DeploymentError> {
        match &self.exchange {
            Exchanged::Unused => Ok(None),
            Exchanged::Unread(failure) => Err(DeploymentError::from(Arc::clone(failure)).during("publish what this environment grants and imports")),
            Exchanged::Read { participant, .. } | Exchanged::Announced { participant, .. } => Ok(Some(Participant { hosts: hosts.clone(), ..participant.clone() })),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONSUMERS]

fn is_holding(object: &Address, lease: &Lease<Backends>) -> bool { lease.uses.values().any(|used| !(used.yields && ends_with_its_program(object))) }

pub(crate) fn borrowers(grants: &BTreeMap<Address, Grant<Backends>>) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> { consumers(grants, is_holding) }

pub(crate) fn yielding_borrowers(grants: &BTreeMap<Address, Grant<Backends>>) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    consumers(grants, |object, lease| !lease.uses.is_empty() && !is_holding(object, lease))
}

pub(crate) fn pool_users(grants: &BTreeMap<Address, Grant<Backends>>) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    consumers(grants, |_, lease| {
        let mut served = lease.logins.iter().filter(|login| !matches!(login.stage, Stage::Ending)).filter_map(|login| login.server.as_ref());
        lease.terms.fields.contains_key(&Property::PoolUrl) && served.any(|served| served.hosted.is_none() && matches!(served.content, Content::Database(_)))
    })
}

pub(crate) fn consumers(grants: &BTreeMap<Address, Grant<Backends>>, concerns: impl Fn(&Address, &Lease<Backends>) -> bool) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    let leases = grants.iter().flat_map(|(object, grant)| grant.leases().map(move |(consumer, _, lease)| (object, consumer, lease)));
    grouped(leases.filter(|(object, _, lease)| concerns(object, lease)).map(|(object, consumer, _)| (object.clone(), [consumer.clone()])))
}

// --- [CHANGES]

pub(crate) async fn renew(
    lender @ (_, operator, named, claim): (&Run, &Operator<'_>, &Environment, &Claim),
    objects: &BTreeSet<Address>,
    rotation: Uuid,
) -> Result<(BTreeMap<Address, BTreeSet<EnvironmentAddress>>, Vec<DeploymentError>), StateFailure> {
    if objects.is_empty() {
        return Ok((BTreeMap::new(), Vec::new()));
    }
    claim.keep(&objects.iter().fold(claim.state().ledger(), |ledger, object| ledger.rotate(object, rotation))).await?;
    let state = claim.state();
    let grants = Grants::read(operator, Some(&state)).await;
    let failures = grants.lend(lender, &grants.standing(named, &state, claim.scope().clone()), |_| true).await;
    let former = consumers(&claim.state().grants, |_, lease| lease.holds_former()).into_iter().filter(|(object, _)| objects.contains(object));
    Ok((former.collect(), failures))
}

pub(crate) async fn share(operator: &Operator<'_>) -> Result<(), DeploymentError> {
    match Grants::read(operator, Some(&operator.state().await?)).await.exchange {
        Exchanged::Unused => Ok(()),
        Exchanged::Unread(failure) => Err(DeploymentError::from(failure).during("have other backends seal logins for the present readers")),
        Exchanged::Read { participant, .. } | Exchanged::Announced { participant, .. } => Ok(participant.share().await?),
    }
}

// --- [CONTROLLERS]

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &crate::host::Host) -> Result<(), DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let looking = async || {
        let grants = Grants::read(&operator, Some(&operator.state().await?)).await;
        let state = operator.state().await?;
        let declaration = grants.recorded(named, &state, Scope::everything());
        let Some(participant) = grants.participant(&declaration)? else { return Ok(None) };
        let reading = grants.exchange.reading().ok();
        let is_read = |object: &Address, supply: &Supply| reading.is_some_and(|reading| reading.supplies(object).any(|(_, read)| read == supply));
        participant.resupply(|object, supply| state.resupplied(object, supply).filter(|_| is_read(object, supply))).await?;
        let ended = grants.ended(named, &state).await?;
        let is_ending = state.running_programs().any(|(owner, _)| ended.contains(&owner));
        let is_settled = participant.is_reconciled(&state.ledger(), &declaration.lending).await? && !is_ending && !grants.brings_logins(&state);
        Ok::<_, DeploymentError>(state.releases.whole().filter(|_| state.is_operated() && !is_settled).map(|release| release.revision.id))
    };
    match run.bounded(looking).await? {
        Some(revision) => Box::pin(rollback::reconcile(run, document, environment, host, revision)).await,
        None => Ok(()),
    }
}

pub(crate) async fn changes(run: &Run, document: &Document, environment: &Name, host: &crate::host::Host, interval: Duration) -> Result<BoxStream<'static, ()>, DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let following = async || {
        let state = operator.state().await?;
        let grants = Grants::read(&operator, Some(&state)).await;
        let consumers = named.grants.iter().flat_map(|grant| BTreeSet::from(grant.to.clone())).chain(state.leases().map(|(_, consumer, _)| consumer.clone()));
        let others = grants.producers(&state).into_iter().chain(consumers).collect::<BTreeSet<_>>();
        let published = grants.exchange.participant().map(|participant| participant.changes(others, interval));
        let lent = named.grants.iter().map(|grant| &grant.from).chain(state.grants.keys());
        let servers = lent.filter_map(|object| Some(state.services.address(state.services.home(object)?.0).operation())).collect::<BTreeSet<_>>();
        let recorded = operator.store().await?.environment(environment);
        let moved = (!servers.is_empty()).then(|| recorded.changes(&Scope::write(servers), interval));
        Ok::<_, DeploymentError>(stream::select(stream::iter(published).flatten(), stream::iter(moved).flatten()).map(drop).boxed())
    };
    run.bounded(following).await
}

// --- [EXCHANGE]

fn lending(named: &Environment, scope: Scope) -> Lending<Backends> {
    let offers = named.grants.iter().map(|grant| Offer { object: grant.from.clone(), terms: grant.terms(), consumers: grant.to.clone().into() });
    Lending { scope, offers: offers.collect(), homes: BTreeMap::new() }
}

async fn participant(operator: &Operator<'_>, named: &Environment) -> Result<Participant<Backends>, DeploymentError> {
    const ROOT: &str = ".exchange";
    let Operator { document, host, .. } = operator;
    let held = Secrets::exchange(document, Some(named), host).await?;
    let key = match (&document.state, &document.exchange) {
        (Some(store), _) => Some(state_key(&Secrets::state(document, Some(named), host).await?, store)?),
        (None, Some(store)) => Some(state_key(&held, store)?),
        (None, None) => None,
    };
    let shared = operator.store().await?.environment(named.id.name()).readers().await?;
    let store = stored(document.exchange.as_ref().or(document.state.as_ref()), host, &held).await?;
    let renames = document.renames(Some(named));
    let current: Arc<dyn Fn(&Address) -> Address + Send + Sync> = Arc::new(move |recorded| renames.current(recorded));
    Ok(Participant {
        environment: EnvironmentAddress { backend: document.backend.clone(), environment: named.id.clone() },
        readers: shared.or_else(|| key.as_ref().map(|key| key.readers().clone())),
        exchange: Partition { store, root: Path::from(ROOT), key: key.map(Arc::new), .. },
        renames: Some(current),
        ..
    })
}

impl Claim {
    async fn keep(&self, ledger: &Ledger<Backends>) -> Result<(), StateFailure> {
        self.update(|state| {
            state.grants.clone_from(&ledger.grants);
            Ok(())
        })
        .await
    }
}
