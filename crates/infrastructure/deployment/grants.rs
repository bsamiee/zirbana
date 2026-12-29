use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::grant::Access;
use zirbana::names::Name;
use zirbana::project::Renames;
use zirbana::reference::{Address, EnvironmentAddress, RecordedAddress};
use zirbana::resource::connection::Property;
use zirbana::values::View;
use zirbana_placement::reach::Host;
use zirbana_state::StateFailure;

use self::exchange::{Admission, Contract, Exchange, Issued, Publication, Usage};
use self::reach::Server;
use crate::DeploymentError;
use crate::operator::Operator;
use crate::state::grants::{Granted, Offer};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod exchange;
pub(crate) mod imports;
pub(crate) mod logins;
pub(crate) mod reach;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONSUMERS]

#[derive(Debug, Clone)]
pub(crate) struct Consumer {
    pub environment: EnvironmentAddress,
    pub revision: Uuid,
    pub access: Access,
    pub permit: Permit,
    pub participant: Arc<Publication>,
    pub uses: Option<BTreeMap<Address, Usage>>,
    pub is_replaced: bool,
}

impl Consumer {
    fn states_use(&self) -> bool { self.uses.as_ref().is_none_or(|uses| !uses.is_empty()) }

    pub(crate) fn holds(&self) -> bool { self.states_use() }

    pub(crate) fn has_left(&self, generation: Uuid) -> bool {
        let has_moved = |usage: &Usage| usage.on.is_empty() || usage.generation.is_some_and(|current| current != generation);
        self.uses.as_ref().is_some_and(|uses| uses.values().all(has_moved))
    }

    pub(crate) fn replicas(&self) -> usize { self.uses.iter().flat_map(BTreeMap::values).flat_map(|usage| usage.on.values()).sum() }

    pub(crate) fn reserved_connections(&self) -> u32 { self.uses.iter().flat_map(BTreeMap::values).fold(0, |sum, usage| sum.saturating_add(usage.reserved_connections)) }

    pub(crate) fn machines(&self) -> impl Iterator<Item = (&Name, &Host)> {
        let used = self.uses.iter().flat_map(BTreeMap::values).flat_map(|usage| usage.on.keys()).collect::<BTreeSet<_>>();
        self.participant.machines.iter().filter(move |(machine, _)| used.is_empty() || used.contains(machine))
    }
}

// --- [GRANTS]

#[derive(Debug, Clone, Default)]
pub(crate) struct Grants {
    exchange: Option<Exchange>,
    own: Publication,
    others: BTreeMap<EnvironmentAddress, Result<Arc<Publication>, String>>,
    objects: BTreeMap<Address, Granted>,
    failure: Option<String>,
    demands: BTreeMap<Address, BTreeMap<RecordedAddress, BTreeSet<Property>>>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Settlement {
    pub hosts: BTreeMap<Name, Host>,
    pub objects: BTreeMap<Address, (BTreeMap<Property, String>, Option<Server>)>,
    pub uses: BTreeMap<Address, BTreeMap<RecordedAddress, Usage>>,
}

impl Grants {
    // --- [OBSERVATION]

    pub(crate) async fn read(operator: &Operator<'_>, state: Option<&Snapshot>) -> Self {
        match state {
            Some(state) => Self::observe(operator, state).await.unwrap_or_else(|failure| Self { objects: state.grants.clone(), ..Self::unread(operator, &failure) }),
            None => Self::unread(operator, &DeploymentError::Unresolved("the state of this environment")),
        }
    }

    pub(crate) async fn observe(operator: &Operator<'_>, state: &Snapshot) -> Result<Self, DeploymentError> {
        let Some(named) = operator.environment.filter(|named| !named.preview) else { return Ok(Self::default()) };
        let demanding = Self { demands: imports::demands(View { document: operator.document, environment: Some(named) }), ..Self::default() };
        if demanding.concerns(named, state) { demanding.participating(operator, named, state).await } else { Ok(demanding) }
    }

    async fn participating(self, operator: &Operator<'_>, named: &Environment, state: &Snapshot) -> Result<Self, DeploymentError> {
        let exchange = Exchange::open(operator, named).await?;
        let renames = operator.document.renames(Some(named));
        let published = exchange.read(&exchange.own).await?;
        let own = Publication { uses: published.uses.into_iter().map(|(owner, uses)| (renames.current(&owner), uses)).collect(), ..published };
        let objects = offered_objects(named, &renames, &state.grants, &own)?;
        let consumers = objects.values().flat_map(|granted| granted.offers.values()).flat_map(|offer| offer.consumers.keys());
        let producers = self.demands.values().flat_map(BTreeMap::keys).chain(own.uses.values().flat_map(BTreeMap::keys)).map(|contract| &contract.producer);
        let reading = stream::iter(consumers.chain(producers).unique().cloned()).map(async |of| {
            let read = match exchange.read(&of).await {
                Err(failure @ StateFailure::Store(_)) => return Err(failure),
                read => read.map(Arc::new).map_err(|failure| Report::new(failure).to_string()),
            };
            Ok((of, read))
        });
        let others = reading.buffer_unordered(operator.parallel.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<_, _>>()?;
        Ok(Self { exchange: Some(exchange), own, others, objects, failure: None, demands: self.demands })
    }

    fn unread(operator: &Operator<'_>, failure: &DeploymentError) -> Self {
        let demands = imports::demands(View { document: operator.document, environment: operator.environment });
        Self { failure: Some(Report::new(failure).to_string()), demands, ..Self::default() }
    }

    const fn concerns(&self, named: &Environment, state: &Snapshot) -> bool { !(self.demands.is_empty() && named.grants.is_empty() && state.grants.is_empty() && state.announced.is_empty()) }

    pub(crate) fn failure(&self) -> Option<&str> { self.failure.as_deref() }

    pub(crate) const fn is_used(&self) -> bool { self.exchange.is_some() || self.failure.is_some() }

    pub(crate) fn located(self, named: &Environment, hosts: BTreeMap<Name, Host>) -> Self {
        let Self { own: Publication { machines, .. }, .. } = &self;
        let machines = current_machines(named, machines.clone(), hosts);
        Self { own: Publication { machines, ..self.own }, ..self }
    }

    pub(crate) fn consumers(&self) -> BTreeMap<Address, Vec<Consumer>> {
        let consumers = self.objects.iter().map(|(object, granted)| {
            let offers = granted.offers.iter().flat_map(|(&revision, offer)| offer.consumers.iter().map(move |(environment, &permit)| self.consumer(revision, offer, environment, permit)));
            (object.clone(), offers.collect())
        });
        consumers.collect()
    }

    pub(crate) fn logins(&self) -> impl Iterator<Item = (Address, Consumer)> {
        let is_admitted = |consumer: &Consumer| match consumer.permit {
            Permit::Offered => consumer.uses.is_none() || self.exchange.as_ref().is_some_and(|exchange| exchange.is_open_to(&consumer.participant)),
            Permit::Withdrawn => consumer.holds(),
        };
        let admitted = self.consumers().into_iter().flat_map(|(object, consumers)| consumers.into_iter().map(move |consumer| (object.clone(), consumer)));
        admitted.filter(move |(_, consumer)| is_admitted(consumer))
    }

    fn consumer(&self, revision: Uuid, offer: &Offer, environment: &EnvironmentAddress, permit: Permit) -> Consumer {
        let read = self.others.get(environment).and_then(|read| read.as_ref().ok());
        let is_own = |contract: &RecordedAddress| contract.revision == Some(revision) && self.exchange.as_ref().is_some_and(|exchange| exchange.own == contract.producer);
        let used = |(owner, uses): (&Address, &BTreeMap<RecordedAddress, Usage>)| Some((owner.clone(), uses.iter().find(|(contract, _)| is_own(contract))?.1.clone()));
        let participant = read.cloned().unwrap_or_default();
        let issued = self.own.contracts.get(&revision).and_then(|contract| contract.consumers.get(environment)?.issued.as_ref());
        let former = issued.and_then(|issued| issued.credential.readers());
        let is_replaced = former.zip(participant.readers.as_ref()).is_some_and(|(former, readers)| readers.iter().all(|reader| former.iter().all(|held| held != reader)));
        let uses = read.map(|publication| publication.uses.iter().filter_map(used).collect());
        Consumer { environment: environment.clone(), revision, access: offer.terms.access, permit, participant, uses, is_replaced }
    }

    // --- [CHANGES]

    pub(crate) async fn begin(&self, operator: &Operator<'_>, claim: &Claim, planned: &BTreeMap<Address, BTreeMap<RecordedAddress, Usage>>) -> Result<Self, DeploymentError> {
        let Some((exchange, named)) = self.exchange.as_ref().zip(operator.environment).filter(|_| !self.is_silent()) else { return Ok(self.clone()) };
        self.record(claim, &self.objects, announced(planned)).await?;
        let (granted, hosts) = (claim.state().grants.clone(), self.own.machines.clone());
        let mut earlier = BTreeMap::new();
        let starting = exchange.publish(|held| {
            earlier = held.uses.iter().filter(|(owner, _)| planned.contains_key(*owner)).map(|(owner, uses)| (owner.clone(), uses.clone())).collect();
            let uses = imports::joined(held.uses.into_iter().chain(planned.clone()));
            Ok(Publication { machines: current_machines(named, held.machines, hosts), contracts: permitted(claim, held.contracts, &granted), uses, ..held })
        });
        starting.await?;
        let current = Self { demands: self.demands.clone(), ..Self::default() }.participating(operator, named, &claim.state()).await?;
        let mut started = planned.iter().flat_map(|(owner, uses)| uses.keys().filter(move |contract| self.own.uses.get(owner).is_none_or(|earlier| !earlier.contains_key(*contract))));
        let Some(refused) = started.find(|contract| current.permit(contract) != Some(Permit::Offered)) else { return Ok(current) };
        let returning = exchange.publish(|held| {
            let beside = held.uses.into_iter().filter(|(owner, _)| !planned.contains_key(owner));
            Ok(Publication { uses: beside.chain(earlier).collect(), ..held })
        });
        returning.await?;
        Err(DeploymentError::Stale { environment: operator.name(), reason: format!("`{}` withdrew {} after the plan was made", refused.producer, refused.address) })
    }

    pub(crate) async fn settle(&self, operator: &Operator<'_>, claim: &Claim, settlement: Settlement) -> Result<(), DeploymentError> {
        self.failure.as_ref().map_or(Ok(()), |reason| Err(DeploymentError::Reported(format!("what this environment grants and imports could not be published: {reason}"))))?;
        let Settlement { hosts, objects, uses } = settlement;
        let uses = uses.into_iter().filter(|(owner, contracts)| claim.writes(owner) && !contracts.is_empty()).collect::<BTreeMap<_, _>>();
        let current = announced(&uses);
        let Some((exchange, named)) = self.exchange.as_ref().zip(operator.environment).filter(|_| !self.is_silent()) else { return Ok(announce(claim, current).await?) };
        let consumers = self.consumers();
        let retained = claim
            .state()
            .grants
            .clone()
            .into_iter()
            .filter_map(|(object, granted)| Some((object.clone(), granted.retained(|revision, consumer| states_use(&consumers, &object, revision, consumer))?)))
            .collect();
        self.record(claim, &retained, BTreeMap::new()).await?;
        let (state, renames) = (claim.state(), operator.document.renames(Some(named)));
        let publishing = exchange.publish(|held| {
            let contracts = state
                .grants
                .iter()
                .filter(|(object, _)| claim.writes(object))
                .flat_map(|(object, granted)| granted.offers.iter().map(move |(revision, offer)| (object, granted.identity, revision, offer)));
            let contracts = contracts.map(|(object, identity, &revision, offer)| {
                let former = held.contracts.get(&revision);
                let (known, reached) = former.map_or_default(|contract| (contract.values.clone(), contract.server.clone()));
                let (values, server) = objects.get(object).cloned().unwrap_or_default();
                let (values, server) = (known.into_iter().chain(values).collect(), server.or(reached));
                let admissions = offer.consumers.iter().map(|(consumer, &permit)| {
                    let issued = former.and_then(|contract| contract.consumers.get(consumer)?.issued.as_ref());
                    Ok((consumer.clone(), Admission { permit, issued: self.issued(&state, object, (revision, consumer), issued)? }))
                });
                let consumers = admissions.collect::<Result<_, StateFailure>>()?;
                Ok((revision, Contract { identity, object: object.clone(), terms: offer.terms.clone(), values, server, consumers }))
            });
            let contracts = contracts.collect::<Result<Vec<_>, StateFailure>>()?;
            let contracts = held.contracts.into_iter().filter(|(_, contract)| !claim.writes(&renames.current(&contract.object))).chain(contracts).collect();
            let machines = current_machines(named, held.machines, hosts);
            let uses = held.uses.into_iter().filter(|(owner, _)| !claim.writes(&renames.current(owner))).chain(uses).collect();
            Ok(Publication { machines, contracts, uses, ..held })
        });
        publishing.await?;
        Ok(announce(claim, current).await?)
    }

    pub(crate) async fn withdraw(&self, operator: &Operator<'_>, claim: &Claim, objects: &BTreeSet<Address>) -> Result<Self, DeploymentError> {
        let Some(exchange) = &self.exchange else { return Ok(self.clone()) };
        let is_leaving = |object: &Address| objects.iter().any(|above| above.contains(object));
        let recorded = claim.state().grants.clone().into_iter().map(|(object, granted)| if is_leaving(&object) { (object, granted.withdrawn()) } else { (object, granted) }).collect();
        self.record(claim, &recorded, BTreeMap::new()).await?;
        exchange.publish(|held| Ok(Publication { contracts: permitted(claim, held.contracts, &recorded), ..held })).await?;
        Ok(Self { objects: recorded, ..Self::observe(operator, &claim.state()).await? })
    }

    // --- [RECORDS]

    const fn is_silent(&self) -> bool { self.objects.is_empty() && self.others.is_empty() && self.own.contracts.is_empty() && self.own.uses.is_empty() }

    async fn record(&self, claim: &Claim, objects: &BTreeMap<Address, Granted>, announced: BTreeMap<Address, BTreeSet<RecordedAddress>>) -> Result<(), StateFailure> {
        claim
            .update(|state| {
                state.grants.retain(|object, _| !claim.writes(object) || objects.contains_key(object));
                state.grants.extend(objects.iter().filter(|(object, _)| claim.writes(object)).map(|(object, granted)| (object.clone(), granted.clone())));
                state.announced.extend(announced);
                Ok(())
            })
            .await
    }

    fn permit(&self, contract: &RecordedAddress) -> Option<Permit> {
        let publication = self.others.get(&contract.producer)?.as_ref().ok()?;
        Some(publication.contracts.get(&contract.revision?)?.consumers.get(&self.exchange.as_ref()?.own)?.permit)
    }

    fn issued(&self, state: &Snapshot, object: &Address, (revision, consumer): (Uuid, &EnvironmentAddress), former: Option<&Issued>) -> Result<Option<Issued>, StateFailure> {
        let read = self.others.get(consumer).and_then(|read| read.as_ref().ok());
        match (state.granted_credential(object, consumer, revision), read, &self.exchange) {
            (Some(credential), Some(participant), Some(exchange)) => exchange.issue(credential, participant, former),
            (Some(_), None, _) => Ok(former.cloned()),
            (None, ..) | (_, _, None) => Ok(None),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn announced(uses: &BTreeMap<Address, BTreeMap<RecordedAddress, Usage>>) -> BTreeMap<Address, BTreeSet<RecordedAddress>> {
    uses.iter().map(|(owner, uses)| (owner.clone(), uses.keys().cloned().collect())).collect()
}

async fn announce(claim: &Claim, current: BTreeMap<Address, BTreeSet<RecordedAddress>>) -> Result<(), StateFailure> {
    claim
        .update(|state| {
            state.announced.retain(|owner, _| !claim.writes(owner));
            state.announced.extend(current);
            Ok(())
        })
        .await
}

fn states_use(consumers: &BTreeMap<Address, Vec<Consumer>>, object: &Address, revision: Uuid, environment: &EnvironmentAddress) -> bool {
    consumers.get(object).into_iter().flatten().any(|consumer| consumer.revision == revision && consumer.environment == *environment && consumer.states_use())
}

fn offered_objects(named: &Environment, renames: &Renames, recorded: &BTreeMap<Address, Granted>, own: &Publication) -> Result<BTreeMap<Address, Granted>, serde_json::Error> {
    let known = own.contracts.iter().fold(recorded.clone(), |mut known, (&revision, Contract { identity, object, terms, consumers, .. })| {
        let granted = known.entry(renames.current(object)).or_insert_with(|| Granted { identity: *identity, offers: BTreeMap::new() });
        if granted.identity == *identity {
            let permits = || consumers.iter().map(|(consumer, admission)| (consumer.clone(), admission.permit)).collect();
            granted.offers.entry(revision).or_insert_with(|| Offer { terms: terms.clone(), consumers: permits() });
        }
        known
    });
    let grants = named.grants.iter().map(|grant| (&grant.from, Some(grant))).chain(known.keys().map(|object| (object, None)));
    let grants = grouped::<_, _, Vec<_>>(grants);
    let objects = grants.into_iter().map(|(object, grants)| {
        let granted = known.get(object).cloned().unwrap_or_else(|| Granted { identity: Uuid::new_v4(), offers: BTreeMap::new() });
        Ok((object.clone(), granted.offered(grants)?))
    });
    objects.collect()
}

fn current_machines(named: &Environment, published: BTreeMap<Name, Host>, observed: BTreeMap<Name, Host>) -> BTreeMap<Name, Host> {
    let is_declared = |name: &Name| named.machines.iter().any(|machine| machine.id.name() == name);
    published.into_iter().chain(observed).filter(|(name, _)| is_declared(name)).collect()
}

fn permitted(claim: &Claim, contracts: BTreeMap<Uuid, Contract>, objects: &BTreeMap<Address, Granted>) -> BTreeMap<Uuid, Contract> {
    let offers = objects.iter().filter(|(object, _)| claim.writes(object)).flat_map(|(_, granted)| &granted.offers).collect::<BTreeMap<_, _>>();
    let stated = contracts.into_iter().map(|(revision, contract)| {
        let Some(offer) = offers.get(&revision) else { return (revision, contract) };
        let permits = contract.consumers.into_iter().map(|(consumer, admission)| {
            let permit = offer.consumers.get(&consumer).copied().unwrap_or(admission.permit);
            (consumer, Admission { permit, ..admission })
        });
        (revision, Contract { consumers: permits.collect(), ..contract })
    });
    stated.collect()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::state::grants::Permit;
