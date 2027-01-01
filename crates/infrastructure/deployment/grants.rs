use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::StreamExt;
use futures::future::OptionFuture;
use futures::stream::{self, BoxStream};
use itertools::chain;
use object_store::path::Path;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::grant::KnownSince;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, RecordedAddress};
use zirbana::resource::connection::Property;
use zirbana_reachability::networks::Host;
use zirbana_state::exchange::{ContractId, Declaration, Home, Lease, Ledger, Offer, Participant, Permit, Reading, Receipt, Stage, Task};
use zirbana_state::{Partition, Scope, StateFailure};

use self::imports::{Absence, demands, identified};
use crate::accounts::Secrets;
use crate::network::connectivity::Connectivity;
use crate::notes::Note;
use crate::operator::{Claimed, Operator};
use crate::state::grants::{Backends, Content, Supply, ends_with_its_program};
use crate::state::{Claim, Snapshot, state_key, stored};
use crate::{DeploymentError, during};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod access;
pub(crate) mod imports;
mod logins;
mod supplies;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct Grants {
    exchange: Result<Option<Reading<Backends>>, DeploymentError> = Ok(None),
    demands: BTreeMap<Address, BTreeMap<RecordedAddress, BTreeSet<Property>>>,
    offers: Vec<Offer<Backends>>,
    hosts: BTreeMap<ComputeTarget, Host<String>>,
}

impl Grants {
    pub(crate) fn failure(&self) -> Option<&DeploymentError> { self.exchange.as_ref().err() }
    pub(crate) const fn is_used(&self) -> bool { !matches!(self.exchange, Ok(None)) }

    pub(crate) fn located(self, connectivity: &Connectivity<'_>) -> Self { Self { hosts: self.hosts.into_iter().chain(connectivity.located()).collect(), ..self } }

    pub(crate) async fn observed(&self, state: &Snapshot, declaration: &Declaration<Backends>) -> Result<Ledger<Backends>, StateFailure> {
        match self.reading() {
            Ok(reading) => reading.participant.observe(state.grants.clone(), declaration).await,
            Err(_) => Ok(state.grants.clone()),
        }
    }

    pub(crate) async fn ended(&self, state: &Snapshot) -> Result<BTreeSet<Address>, StateFailure> {
        let declaration = self.recorded(state, Scope::everything());
        let observing = (!state.yielding.is_empty()).then(|| self.observed(state, &declaration));
        let used = OptionFuture::from(observing).await.transpose()?.map_or_default(|ledger| borrowers(&ledger));
        Ok(state.yielding.iter().filter(|(_, objects)| !objects.iter().any(|object| used.contains_key(object))).map(|(owner, _)| owner.clone()).collect())
    }

    fn reading(&self) -> Result<&Reading<Backends>, Absence> {
        match &self.exchange {
            Ok(reading) => reading.as_ref().ok_or(Absence::Ungranted),
            Err(failure) => Err(Absence::Unread { reason: failure.to_string() }),
        }
    }

    fn producers(&self, state: &Snapshot) -> BTreeSet<EnvironmentAddress> {
        let waiting = state.waiting.values().map(|release| &release.imports);
        let demanded = self.demands.values().chain(waiting).flat_map(BTreeMap::keys).chain(state.imports().into_values().flat_map(BTreeMap::keys));
        demanded.map(|contract| contract.producer.clone()).collect()
    }

    // --- [DECLARATION]

    pub(crate) fn declaration(&self, connectivity: &Connectivity<'_>, scope: Scope) -> Declaration<Backends> {
        let Connectivity { placement, state, .. } = connectivity;
        let declared = connectivity.environment.machines.iter().map(|machine| (ComputeTarget::from(machine.id.clone()), None));
        let located = connectivity.located().into_iter().map(|(target, host)| (target, Some(host)));
        let planned = self.planned_uses(&connectivity.view, placement);
        let homes = supplies::homes(connectivity, self.lent(state));
        Declaration { scope, hosts: declared.chain(located).collect(), offers: self.offers.clone(), homes, uses: state.announced(planned) }
    }

    pub(crate) fn recorded(&self, state: &Snapshot, scope: Scope) -> Declaration<Backends> {
        let hosts = self.hosts.keys().filter(|target| target.try_as_machine_ref().is_none_or(|machine| state.hosts.contains_key(machine)));
        let homes = self.lent(state).into_iter().filter_map(|object| {
            let server = match KnownSince::of(object.kind())? {
                KnownSince::Login => Some(supplies::recorded(state, object)?),
                KnownSince::Definition | KnownSince::Order => None,
            };
            let is_here = |generation| state.lent_login(object, generation).is_some_and(|login| login.server == server);
            let published = self.reading().ok().and_then(|reading| reading.supplies(object).find(|(generation, _)| is_here(*generation)));
            let supply = published.and_then(|(_, supply)| state.resupplied(object, supply));
            Some((object.clone(), Home { server, supply }))
        });
        let is_demanded = |program: &Address, id: &ContractId<EnvironmentAddress>| {
            let mut demanded = self.demands.get(program).into_iter().flat_map(BTreeMap::keys);
            demanded.any(|contract| identified(contract).as_ref() == Some(id))
        };
        let awaited = self.uses().filter(|(program, id, used)| !state.is_stopped() && used.taken.is_none() && is_demanded(program, id));
        let awaited = awaited.map(|(program, id, used)| ((program.clone(), id.clone()), used.clone()));
        Declaration { scope, hosts: hosts.map(|target| (target.clone(), None)).collect(), offers: self.offers.clone(), homes: homes.collect(), uses: state.announced(awaited) }
    }

    fn remaining(&self, state: &Snapshot, scope: Scope, is_leaving: impl Fn(&Address) -> bool) -> Declaration<Backends> {
        let offers = state.grants.offers().into_iter().filter(|offer| !is_leaving(&offer.object)).collect();
        Declaration { offers, ..self.recorded(state, scope) }
    }

    fn lent<'held>(&'held self, state: &'held Snapshot) -> BTreeSet<&'held Address> { self.offers.iter().map(|offer| &offer.object).chain(state.grants.leases().map(|(object, ..)| object)).collect() }

    // --- [DEPLOYMENT]

    pub(crate) async fn observe(&self, claim: &Claim, declaration: &Declaration<Backends>) -> Result<(), StateFailure> { claim.record_grants(&self.observed(&claim.state(), declaration).await?).await }

    pub(crate) async fn begin(&self, claim: &Claim, declaration: &Declaration<Backends>) -> Result<Self, DeploymentError> {
        if self.reading().is_ok() {
            self.observe(claim, declaration).await?;
        }
        Ok(self.announcing(declaration).await)
    }

    pub(crate) async fn announced(&self) -> Self { self.announcing(&Declaration { scope: Scope::default(), .. }).await }

    pub(crate) fn require_receipts(&self, program: &Address, planned: &BTreeMap<RecordedAddress, Receipt>, environment: &Name) -> Result<(), DeploymentError> {
        let received = self.receipts(program);
        planned.iter().find(|(contract, receipt)| received.get(*contract) != Some(*receipt)).map_or(Ok(()), |(contract, _)| {
            Err(DeploymentError::stale(environment, format!("`{}` gives {program} another login or server for `{}` than at the plan", contract.producer, contract.address)))
        })
    }

    pub(crate) async fn settle(&self, claimed: &Claimed<'_>, declaration: &Declaration<Backends>, performs: impl Fn(&Task<Backends>) -> bool) -> Result<(), DeploymentError> {
        let Some(participant) = self.participant()? else { return Ok(()) };
        let save = async |ledger: &Ledger<Backends>| Ok::<_, DeploymentError>(claimed.claim.record_grants(ledger).await?);
        let perform = async |tasks: Vec<Task<Backends>>| Box::pin(claimed.change_logins(tasks.into_iter().filter(&performs).collect())).await;
        let (_, failures) = participant.reconcile(claimed.state().grants.clone(), declaration, save, perform).await?;
        DeploymentError::all(failures)
    }

    async fn announcing(&self, declaration: &Declaration<Backends>) -> Self {
        let Ok(reading) = self.reading() else { return self.clone() };
        Self { exchange: reading.participant.begin(declaration).await.map(Some).map_err(DeploymentError::from), ..self.clone() }
    }

    fn participant(&self) -> Result<Option<&Participant<Backends>>, DeploymentError> {
        match &self.exchange {
            Ok(reading) => Ok(reading.as_ref().map(|reading| &reading.participant)),
            Err(failure) => Err(failure.clone().during("publish what this environment grants and imports")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONSUMERS]

pub(crate) fn borrowers(ledger: &Ledger<Backends>) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> { consumers(ledger, is_holding) }

pub(crate) fn yielding_borrowers(ledger: &Ledger<Backends>) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    consumers(ledger, |object, lease| !lease.uses.is_empty() && !is_holding(object, lease))
}

pub(crate) fn stranded(ledger: &Ledger<Backends>, Declaration { homes, .. }: &Declaration<Backends>) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    let is_reached = |object: &Address| homes.get(object).is_some_and(|home| home.supply.is_some());
    consumers(ledger, |object, lease| is_holding(object, lease) && ends_with_its_program(object) && !is_reached(object))
}

pub(crate) fn notes(ledger: &Ledger<Backends>, is_declared: impl Fn(&Address) -> bool) -> impl Iterator<Item = Note> {
    let yielding = yielding_borrowers(ledger).into_iter().filter(move |(object, _)| !is_declared(object));
    let pooled = consumers(ledger, |_, lease| {
        let mut served = lease.logins.iter().filter(|login| !matches!(login.stage, Stage::Ending)).filter_map(|login| login.server.as_ref());
        lease.terms.fields.contains(&Property::PoolUrl) && served.any(|served| served.hosted.is_none() && matches!(served.content, Content::Database(_)))
    });
    let revoked = consumers(ledger, |_, lease| lease.permit == Permit::Revoked);
    chain!(
        yielding.map(|(object, users)| Note::YieldingUse { object, users }),
        pooled.into_iter().map(|(database, consumers)| Note::SharedPooler { database, consumers }),
        revoked.into_iter().map(|(object, consumers)| Note::RevokedGrant { object, consumers }),
    )
}

pub(crate) fn consumers(ledger: &Ledger<Backends>, concerns: impl Fn(&Address, &Lease<Backends>) -> bool) -> BTreeMap<Address, BTreeSet<EnvironmentAddress>> {
    grouped(ledger.leases().filter(|(object, _, lease)| concerns(object, lease)).map(|(object, consumer, _)| (object.clone(), [consumer.clone()])))
}

fn is_holding(object: &Address, lease: &Lease<Backends>) -> bool { lease.uses.values().any(|used| !(used.yields && ends_with_its_program(object))) }

// --- [CHANGES]

impl Claimed<'_> {
    pub(crate) async fn settle_lending(&self, is_leaving: impl Fn(&Address) -> bool, performs: impl Fn(&Task<Backends>) -> bool) -> Result<(), DeploymentError> {
        let state = self.state();
        let grants = self.grants(Some(&state)).await;
        grants.settle(self, &grants.remaining(&state, self.claim.scope().clone(), is_leaving), performs).await
    }

    pub(crate) async fn renew_logins(&self, objects: &BTreeSet<Address>, rotation: Uuid) -> Result<(BTreeMap<Address, BTreeSet<EnvironmentAddress>>, Vec<DeploymentError>), StateFailure> {
        if objects.is_empty() {
            return Ok((BTreeMap::new(), Vec::new()));
        }
        self.claim.record_grants(&objects.iter().fold(self.state().grants.clone(), |ledger, object| ledger.rotate(object, rotation))).await?;
        let lent = self.settle_lending(|_| false, |_| true).await;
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
        let demanding = Grants { demands: demands(self), offers: offers.collect(), ..Grants::default() };
        let Some(state) = state else { return Grants { exchange: Err(DeploymentError::unresolved("the state of this environment")), ..demanding } };
        let is_concerned = !(demanding.demands.is_empty() && demanding.offers.is_empty() && state.grants.is_empty() && state.waiting.is_empty() && state.imports().is_empty());
        match self.participant().await {
            Ok(participant) => {
                let reading = participant.read(demanding.producers(state)).await;
                let hosts = reading.hosts(&participant.environment).map_or_default(Clone::clone);
                let is_used = is_concerned || reading.uses().next().is_some();
                Grants { exchange: Ok(is_used.then_some(reading)), hosts, ..demanding }
            }
            Err(failure) if is_concerned => Grants { exchange: Err(failure), ..demanding },
            Err(_) => demanding,
        }
    }

    pub(crate) async fn observed_grants(&self, state: &Snapshot) -> Result<Ledger<Backends>, DeploymentError> {
        let observing = async || {
            let grants = self.grants(Some(state)).await;
            Ok::<_, DeploymentError>(grants.observed(state, &grants.recorded(state, Scope::everything())).await?)
        };
        self.run.bounded(observing).await
    }

    pub(crate) async fn share_exchange(&self) -> Result<(), DeploymentError> {
        let exchange = self.grants(Some(&self.state().await?)).await.exchange;
        match exchange.map_err(during("have other backends seal logins for the present readers"))? {
            Some(reading) => Ok(reading.participant.publish(&Declaration { scope: Scope::default(), .. }).await?),
            None => Ok(()),
        }
    }

    pub(crate) async fn settle_grants(&self) -> Result<(), DeploymentError> {
        let looking = async || {
            let grants = self.grants(Some(&self.state().await?)).await;
            let state = self.state().await?;
            let declaration = grants.recorded(&state, Scope::everything());
            let Some(participant) = grants.participant()? else { return Ok(None) };
            let is_read = |object: &Address, supply: &Supply| grants.reading().is_ok_and(|reading| reading.supplies(object).any(|(_, read)| read == supply));
            participant.resupply(|object, supply| state.resupplied(object, supply).filter(|_| is_read(object, supply))).await?;
            let ended = grants.ended(&state).await?;
            let is_ending = state.running_programs().any(|(owner, _)| ended.contains(&owner));
            let is_settled = participant.is_reconciled(&state.grants, &declaration).await? && !is_ending && !grants.brings_logins(&state);
            Ok::<_, DeploymentError>(state.operated().filter(|_| !is_settled).map(|release| release.revision.id))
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
            let consumers = grants.offers.iter().flat_map(|offer| &offer.consumers).chain(state.grants.leases().map(|(_, consumer, _)| consumer)).cloned();
            let others = grants.producers(&state).into_iter().chain(consumers).collect::<BTreeSet<_>>();
            let published = grants.reading().ok().map(|reading| reading.participant.changes(others, interval));
            let servers = grants.lent(&state).into_iter().filter_map(|object| Some(state.services.server_of(object)?.0.address().operation())).collect::<BTreeSet<_>>();
            let recorded = self.partition().await?;
            let moved = (!servers.is_empty()).then(|| recorded.changes(&Scope::write(servers), interval));
            Ok::<_, DeploymentError>(stream::select(stream::iter(published).flatten(), stream::iter(moved).flatten()).map(drop).boxed())
        };
        self.run.bounded(following).await
    }

    async fn participant(&self) -> Result<Participant<Backends>, DeploymentError> {
        const ROOT: &str = ".exchange";
        let (named, document, host) = (self.environment, self.document, self.host);
        let held = Secrets::read(self.secret_sources().exchange, &self.run.reads, host).await?;
        let key = match (&document.state, &document.exchange) {
            (Some(store), _) => Some(state_key(&Secrets::read(self.secret_sources().state, &self.run.reads, host).await?, store)?),
            (None, Some(store)) => Some(state_key(&held, store)?),
            (None, None) => None,
        };
        let shared = self.partition().await?.readers().await?;
        let store = stored(document.exchange.as_ref().or(document.state.as_ref()), host, &held).await?;
        let renames = self.renames();
        let current: Arc<dyn Fn(&Address) -> Address + Send + Sync> = Arc::new(move |recorded| renames.current(recorded));
        Ok(Participant {
            environment: EnvironmentAddress { backend: document.backend.clone(), environment: named.id.clone() },
            readers: shared.or_else(|| key.as_ref().map(|key| key.readers().clone())),
            exchange: Partition { store, root: Path::from(ROOT), key: key.map(Arc::new), .. },
            renames: current,
        })
    }
}

impl Claim {
    async fn record_grants(&self, ledger: &Ledger<Backends>) -> Result<(), StateFailure> { self.update(|state| state.grants.clone_from(ledger)).await }
}
