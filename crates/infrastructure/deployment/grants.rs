use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::{self, BoxStream};
use object_store::path::Path;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Kind, RecordedAddress};
use zirbana::resource::connection::Property;
use zirbana::values::View;
use zirbana_reachability::networks::Host;
use zirbana_state::exchange::{Announcement, Borrowing, ContractId, Grant, Home, Lease, Ledger, Lending, Offer, Participant, Reading, Receipt, Stage, Task};
use zirbana_state::{Partition, Scope, StateFailure};

use self::imports::{Absence, demands, identified};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::errors::both;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::grants::{Backends, Content, Supply, ends_with_its_program, leases};
use crate::state::{Claim, Snapshot, state_key, stored};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod access;
pub(crate) mod imports;
mod logins;
mod supplies;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Exchanged {
    participant: Participant<Backends>,
    reading: Reading<Backends>,
    announcement: Option<Announcement<Backends>>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Grants {
    exchange: Result<Option<Exchanged>, Arc<DeploymentError>> = Ok(None),
    demands: BTreeMap<Address, BTreeMap<RecordedAddress, BTreeSet<Property>>>,
    offers: Vec<Offer<Backends>>,
    hosts: BTreeMap<ComputeTarget, Host<String>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    hosts: BTreeMap<ComputeTarget, Option<Host<String>>>,
    lending: Lending<Backends>,
    borrowing: Borrowing<Backends>,
}

impl Declaration {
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

    pub(crate) fn failure(&self) -> Option<&Arc<DeploymentError>> { self.exchange.as_ref().err() }

    pub(crate) const fn is_used(&self) -> bool { !matches!(self.exchange, Ok(None)) }

    fn exchanged(&self) -> Result<&Exchanged, Absence> {
        match &self.exchange {
            Ok(exchanged) => exchanged.as_ref().ok_or(Absence::Ungranted),
            Err(failure) => Err(Absence::Unread { reason: Report::new(failure).to_string() }),
        }
    }

    fn producers(&self, state: &Snapshot) -> BTreeSet<EnvironmentAddress> {
        let waiting = state.waiting.values().map(|release| &release.imports);
        let demanded = self.demands.values().chain(waiting).flat_map(BTreeMap::keys).chain(state.imports().into_values().flat_map(BTreeMap::keys));
        demanded.map(|contract| contract.producer.clone()).collect()
    }

    pub(crate) fn located(self, connectivity: &Connectivity<'_>) -> Self { Self { hosts: self.hosts.into_iter().chain(connectivity.located()).collect(), ..self } }

    pub(crate) async fn observed(&self, state: &Snapshot, Declaration { lending, .. }: &Declaration) -> Result<Ledger<Backends>, StateFailure> {
        match self.exchanged() {
            Ok(Exchanged { participant, .. }) => participant.observe(state.ledger(), lending).await,
            Err(_) => Ok(state.ledger()),
        }
    }

    pub(crate) async fn ended(&self, state: &Snapshot) -> Result<BTreeSet<Address>, StateFailure> {
        let declaration = self.recorded(state, Scope::everything());
        let observing = (!state.yielding.is_empty()).then(|| self.observed(state, &declaration));
        let used = OptionFuture::from(observing).await.transpose()?.map_or_default(|ledger| borrowers(&ledger.grants));
        Ok(state.yielding.iter().filter(|(_, objects)| !objects.iter().any(|object| used.contains_key(object))).map(|(owner, _)| owner.clone()).collect())
    }

    // --- [DECLARATION]

    fn lent<'held>(&'held self, state: &'held Snapshot) -> BTreeSet<&'held Address> { self.offers.iter().map(|offer| &offer.object).chain(state.grants.keys()).collect() }

    pub(crate) fn declaration(&self, connectivity: &Connectivity<'_>, scope: Scope) -> Declaration {
        let Connectivity { placement, state, .. } = connectivity;
        let declared = connectivity.environment.machines.iter().map(|machine| (ComputeTarget::from(machine.id.clone()), None));
        let located = connectivity.located().into_iter().map(|(target, host)| (target, Some(host)));
        let planned = self.planned_uses(connectivity.view, placement);
        let lending = Lending { scope: scope.clone(), offers: self.offers.clone(), homes: supplies::homes(connectivity, self.lent(state)) };
        Declaration { hosts: declared.chain(located).collect(), lending, borrowing: Borrowing { scope, uses: state.announced(planned) } }
    }

    pub(crate) fn recorded(&self, state: &Snapshot, scope: Scope) -> Declaration {
        let hosts = self.hosts.keys().filter(|target| target.try_as_machine_ref().is_none_or(|machine| state.hosts.contains_key(machine)));
        let homes = self.lent(state).into_iter().filter_map(|object| {
            let server = match object.kind() {
                Kind::Process | Kind::Container | Kind::Machine => None,
                _ => Some(supplies::recorded(state, object)?),
            };
            let is_here = |generation| state.lent_login(object, generation).is_some_and(|login| login.server == server);
            let published = self.exchanged().ok().and_then(|exchanged| exchanged.reading.supplies(object).find(|(generation, _)| is_here(*generation)));
            let supply = published.and_then(|(_, supply)| state.resupplied(object, supply));
            Some((object.clone(), Home { server, supply }))
        });
        let is_demanded = |program: &Address, id: &ContractId<EnvironmentAddress>| {
            let mut demanded = self.demands.get(program).into_iter().flat_map(BTreeMap::keys);
            demanded.any(|contract| identified(contract).as_ref() == Some(id))
        };
        let awaited = self.uses().filter(|(program, id, used)| !state.is_stopped() && !used.holding.is_taken() && is_demanded(program, id));
        let awaited = awaited.map(|(program, id, used)| ((program.clone(), id.clone()), used.clone()));
        Declaration {
            hosts: hosts.map(|target| (target.clone(), None)).collect(),
            lending: Lending { scope: scope.clone(), offers: self.offers.clone(), homes: homes.collect() },
            borrowing: Borrowing { scope, uses: state.announced(awaited) },
        }
    }

    pub(crate) fn unchanged(&self, state: &Snapshot, scope: Scope) -> Declaration {
        let Declaration { hosts, lending, borrowing } = self.recorded(state, scope);
        Declaration { hosts, lending: Lending { offers: state.ledger().offers(), ..lending }, borrowing }
    }

    pub(crate) fn borrowing_programs(&self) -> impl Iterator<Item = &Address> { self.uses().map(|(program, ..)| program) }

    // --- [DEPLOYMENT]

    pub(crate) async fn observe(&self, claim: &Claim, declaration: &Declaration) -> Result<(), StateFailure> { claim.record_grants(&self.observed(&claim.state(), declaration).await?).await }

    pub(crate) async fn begin(&self, claim: &Claim, declaration: &Declaration) -> Result<Self, DeploymentError> {
        let Ok(Some(participant)) = self.participant(declaration) else { return Ok(self.clone()) };
        self.observe(claim, declaration).await?;
        Ok(self.announcing(participant, &declaration.borrowing).await)
    }

    pub(crate) async fn announced(&self, state: &Snapshot) -> Self {
        let Ok(Exchanged { participant, .. }) = self.exchanged() else { return self.clone() };
        self.announcing(participant.clone(), &Borrowing { scope: Scope::default(), uses: state.announced([]) }).await
    }

    async fn announcing(&self, participant: Participant<Backends>, borrowing: &Borrowing<Backends>) -> Self {
        let exchange = match participant.begin(borrowing).await {
            Ok(announcement) => Ok(Some(Exchanged { participant, reading: Reading::clone(&announcement), announcement: Some(announcement) })),
            Err(failure) => Err(Arc::new(failure.into())),
        };
        Self { exchange, ..self.clone() }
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

    pub(crate) async fn settle(&self, claimed: &Claimed<'_>, declaration: &Declaration, performs: impl Fn(&Task<Backends>) -> bool) -> Result<(), DeploymentError> {
        let Some(participant) = self.participant(declaration)? else { return Ok(()) };
        let published = participant.publish(&declaration.borrowing).await.map_err(DeploymentError::from);
        let save = async |ledger: &Ledger<Backends>| Ok::<_, DeploymentError>(claimed.claim.record_grants(ledger).await?);
        let perform = async |tasks: Vec<Task<Backends>>| {
            let (performed, failed) = Box::pin(claimed.change_logins(tasks.into_iter().filter(&performs).collect())).await;
            performed.into_iter().map(Ok).chain(failed.into_iter().map(|(object, error)| Err(error.at(object)))).collect()
        };
        let settled = participant.reconcile(claimed.state().ledger(), &declaration.lending, save, perform).await;
        both(published, settled.and_then(|(_, failures)| DeploymentError::all(failures))).map(drop)
    }

    fn participant(&self, Declaration { hosts, .. }: &Declaration) -> Result<Option<Participant<Backends>>, DeploymentError> {
        match &self.exchange {
            Ok(exchanged) => Ok(exchanged.as_ref().map(|Exchanged { participant, .. }| Participant { hosts: hosts.clone(), ..participant.clone() })),
            Err(failure) => Err(DeploymentError::from(Arc::clone(failure)).during("publish what this environment grants and imports")),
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
    grouped(leases(grants).filter(|(object, _, lease)| concerns(object, lease)).map(|(object, consumer, _)| (object.clone(), [consumer.clone()])))
}

// --- [CHANGES]

impl Claimed<'_> {
    pub(crate) async fn renew_logins(&self, objects: &BTreeSet<Address>, rotation: Uuid) -> Result<(BTreeMap<Address, BTreeSet<EnvironmentAddress>>, Vec<DeploymentError>), StateFailure> {
        if objects.is_empty() {
            return Ok((BTreeMap::new(), Vec::new()));
        }
        self.claim.record_grants(&objects.iter().fold(self.state().ledger(), |ledger, object| ledger.rotate(object, rotation))).await?;
        let state = self.state();
        let grants = self.grants(Some(&state)).await;
        let lent = grants.settle(self, &grants.unchanged(&state, self.claim.scope().clone()), |_| true).await;
        let former = consumers(&self.state().grants, |_, lease| lease.holds_former()).into_iter().filter(|(object, _)| objects.contains(object));
        Ok((former.collect(), lent.err().into_iter().collect()))
    }
}

impl Operator<'_> {
    pub(crate) async fn grants(&self, state: Option<&Snapshot>) -> Grants {
        let environment = self.environment;
        if environment.preview {
            return Grants::default();
        }
        let offers = environment.grants.iter().map(|grant| Offer { object: grant.from.clone(), terms: grant.terms(), consumers: grant.to.clone().into() });
        let demanding = Grants { demands: demands(***self), offers: offers.collect(), ..Grants::default() };
        let Some(state) = state else { return Grants { exchange: Err(Arc::new(DeploymentError::Unresolved("the state of this environment"))), ..demanding } };
        let is_concerned = !(demanding.demands.is_empty() && demanding.offers.is_empty() && state.grants.is_empty() && state.waiting.is_empty() && state.imports().is_empty());
        match self.participant().await {
            Ok(participant) => {
                let reading = participant.read(demanding.producers(state)).await;
                let hosts = reading.hosts(&participant.environment).map_or_default(Clone::clone);
                let is_used = is_concerned || reading.uses().next().is_some();
                Grants { exchange: Ok(is_used.then(|| Exchanged { participant, reading, announcement: None })), hosts, ..demanding }
            }
            Err(failure) if is_concerned => Grants { exchange: Err(Arc::new(failure)), ..demanding },
            Err(_) => demanding,
        }
    }

    pub(crate) async fn share_exchange(&self) -> Result<(), DeploymentError> {
        let exchange = self.grants(Some(&self.state().await?)).await.exchange;
        match exchange.map_err(|failure| DeploymentError::from(failure).during("have other backends seal logins for the present readers"))? {
            Some(Exchanged { participant, .. }) => Ok(participant.share().await?),
            None => Ok(()),
        }
    }

    // --- [CONTROLLERS]

    pub(crate) async fn settle_grants(&self) -> Result<(), DeploymentError> {
        let looking = async || {
            let grants = self.grants(Some(&self.state().await?)).await;
            let state = self.state().await?;
            let declaration = grants.recorded(&state, Scope::everything());
            let Some(participant) = grants.participant(&declaration)? else { return Ok(None) };
            let is_read = |object: &Address, supply: &Supply| grants.exchanged().is_ok_and(|exchanged| exchanged.reading.supplies(object).any(|(_, read)| read == supply));
            participant.resupply(|object, supply| state.resupplied(object, supply).filter(|_| is_read(object, supply))).await?;
            let ended = grants.ended(&state).await?;
            let is_ending = state.running_programs().any(|(owner, _)| ended.contains(&owner));
            let is_settled = participant.is_reconciled(&state.ledger(), &declaration.lending).await? && !is_ending && !grants.brings_logins(&state);
            Ok::<_, DeploymentError>(state.releases.whole().filter(|_| state.is_operated() && !is_settled).map(|release| release.revision.id))
        };
        match self.run.bounded(looking).await? {
            Some(revision) => Box::pin(self.repair(revision)).await,
            None => Ok(()),
        }
    }

    pub(crate) async fn grant_changes(&self, interval: Duration) -> Result<BoxStream<'static, ()>, DeploymentError> {
        let following = async || {
            let state = self.state().await?;
            let grants = self.grants(Some(&state)).await;
            let consumers = grants.offers.iter().flat_map(|offer| &offer.consumers).chain(state.leases().map(|(_, consumer, _)| consumer)).cloned();
            let others = grants.producers(&state).into_iter().chain(consumers).collect::<BTreeSet<_>>();
            let published = grants.exchanged().ok().map(|exchanged| exchanged.participant.changes(others, interval));
            let servers = grants.lent(&state).into_iter().filter_map(|object| Some(state.services.address(state.services.home(object)?.0).operation())).collect::<BTreeSet<_>>();
            let recorded = self.partition().await?;
            let moved = (!servers.is_empty()).then(|| recorded.changes(&Scope::write(servers), interval));
            Ok::<_, DeploymentError>(stream::select(stream::iter(published).flatten(), stream::iter(moved).flatten()).map(drop).boxed())
        };
        self.run.bounded(following).await
    }

    // --- [EXCHANGE]

    async fn participant(&self) -> Result<Participant<Backends>, DeploymentError> {
        const ROOT: &str = ".exchange";
        let (named, document, host) = (self.environment, self.document, self.host);
        let held = Secrets::exchange(document, Some(named), host).await?;
        let key = match (&document.state, &document.exchange) {
            (Some(store), _) => Some(state_key(&Secrets::state(document, Some(named), host).await?, store)?),
            (None, Some(store)) => Some(state_key(&held, store)?),
            (None, None) => None,
        };
        let shared = self.partition().await?.readers().await?;
        let store = stored(document.exchange.as_ref().or(document.state.as_ref()), host, &held).await?;
        let renames = View { document, environment: Some(named) }.renames();
        let current: Arc<dyn Fn(&Address) -> Address + Send + Sync> = Arc::new(move |recorded| renames.current(recorded));
        Ok(Participant {
            environment: EnvironmentAddress { backend: document.backend.clone(), environment: named.id.clone() },
            readers: shared.or_else(|| key.as_ref().map(|key| key.readers().clone())),
            exchange: Partition { store, root: Path::from(ROOT), key: key.map(Arc::new), .. },
            renames: Some(current),
            ..
        })
    }
}

impl Claim {
    async fn record_grants(&self, ledger: &Ledger<Backends>) -> Result<(), StateFailure> {
        self.update(|state| {
            state.grants.clone_from(&ledger.grants);
            Ok(())
        })
        .await
    }
}
