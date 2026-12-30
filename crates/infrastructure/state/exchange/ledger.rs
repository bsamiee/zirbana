use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;

use super::publication::{Admission, Contract, ContractId, Issued, Publication, Use};
use super::reading::Reading;
use super::{Exchange, Home, Lending, Offer};
use crate::Scope;
use crate::encryption::{Readers, Sealed};
use crate::errors::StateFailure;
use crate::records::Fingerprint;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LOGINS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage<D> {
    Issuing,
    Active(D),
    Ending,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Login<E: Exchange> {
    pub generation: Uuid,
    pub server: E::Server,
    pub credential: E::Credential,
    pub readers: Option<Readers>,
    pub stage: Stage<E::Demand>,
}

impl<E: Exchange> Login<E> {
    fn draw(server: &E::Server, terms: &E::Terms, readers: Option<&Readers>) -> Self {
        let generation = Uuid::new_v4();
        Self { generation, server: server.clone(), credential: E::draw(server, terms, generation), readers: readers.cloned(), stage: Stage::Issuing }
    }

    const fn is_ending(&self) -> bool { matches!(self.stage, Stage::Ending) }

    fn is_known_only_to(&self, readers: Option<&Readers>) -> bool {
        match (&self.readers, readers) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some(former), Some(readers)) => former.is_subset(readers),
        }
    }

    fn supply<'supply>(&self, home: Option<&'supply Home<E>>, former: &'supply Publication<E>) -> Option<&'supply E::Supply> {
        let observed = home.filter(|home| home.server == self.server).and_then(|home| home.supply.as_ref());
        observed.or_else(|| former.issued().find(|issued| issued.generation == self.generation).map(|issued| &issued.supply))
    }

    fn issued(&self, supply: &E::Supply, former: Option<&Issued<E>>) -> Result<Issued<E>, StateFailure> {
        let sealed = former.filter(|issued| issued.generation == self.generation).map(|issued| &issued.credential).filter(|sealed| sealed.readers() == self.readers.as_ref());
        let credential = sealed.map_or_else(|| Sealed::new(&self.credential, self.readers.clone()), |sealed| Ok(sealed.clone()))?;
        Ok(Issued { generation: self.generation, supply: supply.clone(), credential })
    }

    // --- [TRANSITIONS]

    fn share(self, readers: Option<&Readers>) -> Self {
        match readers {
            readers if self.is_known_only_to(readers) => Self { readers: readers.cloned(), ..self },
            Some(_) | None => self,
        }
    }

    fn end(self) -> Self { Self { stage: Stage::Ending, ..self } }

    fn settle(self, performed: &BTreeMap<Uuid, Task<E>>) -> Option<Self> {
        match performed.get(&self.generation) {
            Some(Task { effect: Effect::Issue(demand), credential, .. }) => Some(Self { credential: credential.clone(), stage: Stage::Active(demand.clone()), ..self }),
            Some(Task { effect: Effect::End, .. }) => None,
            None => Some(self),
        }
    }
}

// --- [LEASES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Permit {
    Offered,
    Withdrawn,
    Revoked,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Lease<E: Exchange> {
    pub terms: E::Terms,
    pub permit: Permit,
    #[serde_as(as = "Vec<(_, _)>")]
    pub uses: BTreeMap<E::Address, Use<E>>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub hosts: BTreeMap<E::Target, E::Host>,
    pub logins: Vec<Login<E>>,
    pub unused: Option<Timestamp>,
}

impl<E: Exchange> Lease<E> {
    fn new(terms: &E::Terms) -> Self { Self { terms: terms.clone(), permit: Permit::Offered, uses: BTreeMap::new(), hosts: BTreeMap::new(), logins: Vec::new(), unused: None } }

    #[must_use]
    pub fn demand(&self) -> E::Demand { self.uses.values().map(|used| used.demand.clone()).sum() }

    #[must_use]
    pub fn holds_former(&self) -> bool {
        let current = self.current().map(|login| login.generation);
        self.uses.values().flat_map(|used| used.holding.generations()).any(|generation| Some(generation) != current)
    }

    pub fn sources(&self) -> impl Iterator<Item = (&E::Target, &E::Host)> {
        self.hosts.iter().filter(|(target, _)| !self.logins.is_empty() && self.uses.values().any(|used| used.on.contains(*target)))
    }

    pub fn holders(&self, generation: Uuid) -> impl Iterator<Item = (&E::Target, &E::Host)> {
        let may_hold = move |used: &Use<E>| !used.holding.is_taken() || used.holding.includes(generation);
        self.hosts.iter().filter(move |(target, _)| self.uses.values().any(|used| may_hold(used) && used.on.contains(*target)))
    }

    fn current(&self) -> Option<&Login<E>> { self.logins.iter().rfind(|login| !login.is_ending()) }

    fn published<'supply>(&self, supply: impl Fn(&Login<E>) -> Option<&'supply E::Supply>) -> Option<(&Login<E>, &'supply E::Supply)> {
        let mut active = self.logins.iter().rev().filter(|login| !self.uses.is_empty() && matches!(login.stage, Stage::Active(_)));
        active.find_map(|login| Some((login, supply(login)?)))
    }

    fn admission(&self, issued: Option<Issued<E>>) -> Option<Admission<E>> {
        match self.permit {
            Permit::Offered => Some(Admission::Offered(issued)),
            Permit::Withdrawn => issued.map(Admission::Withdrawn),
            Permit::Revoked => Some(Admission::Revoked),
        }
    }

    fn effect(&self, login: &Login<E>) -> Option<Effect<E::Demand>> {
        let demand = (!self.uses.is_empty()).then(|| self.demand());
        match &login.stage {
            Stage::Issuing => demand.map(Effect::Issue),
            Stage::Active(applied) => demand.filter(|demand| demand != applied).map(Effect::Issue),
            Stage::Ending => Some(Effect::End),
        }
    }

    // --- [TRANSITIONS]

    fn observe(self, (revision, consumer): &(Uuid, E::Environment), server: Option<&E::Server>, reading: &Reading<E>) -> Option<Self> {
        let observed = match (self.permit, reading.publication(consumer)) {
            (Permit::Offered | Permit::Withdrawn, Ok(publication)) => {
                let contract = ContractId { producer: reading.participant.environment.clone(), revision: *revision };
                let is_sealable = publication.readers.is_some() || reading.participant.readers.is_none();
                self.used(publication, &contract).renew(server.filter(|_| is_sealable), publication.readers.as_ref()).end_former(reading)
            }
            (Permit::Offered | Permit::Withdrawn, Err(_)) | (Permit::Revoked, _) => self,
        };
        let unused = observed.uses.is_empty().then(|| observed.unused.unwrap_or(reading.at));
        (observed.permit != Permit::Withdrawn || !observed.logins.is_empty()).then_some(Self { unused, ..observed })
    }

    fn used(self, publication: &Publication<E>, contract: &ContractId<E::Environment>) -> Self {
        let uses = publication.uses_of(contract).filter(|(_, used)| self.permit == Permit::Offered || used.holding.is_taken());
        Self { uses: uses.map(|(program, used)| (program.clone(), used.clone())).collect(), hosts: publication.hosts.clone(), ..self }
    }

    fn renew(self, server: Option<&E::Server>, readers: Option<&Readers>) -> Self {
        let may_hold = !self.uses.is_empty() && (self.permit == Permit::Offered || self.current().is_some());
        let Some(server) = server.filter(|_| may_hold) else { return self };
        let is_current = self.current().is_some_and(|login| login.server == *server && login.is_known_only_to(readers));
        let next = (!is_current).then(|| Login::<E>::draw(server, &self.terms, readers));
        let logins = self.logins.into_iter().map(|login| login.share(readers)).chain(next).collect();
        Self { logins, ..self }
    }

    fn end_former(self, reading: &Reading<E>) -> Self {
        let current = self.current().filter(|_| !self.uses.is_empty()).map(|login| login.generation);
        let generations = self.uses.values().flat_map(|used| used.holding.generations()).chain(current).collect::<BTreeSet<_>>();
        let (former, logins) = self.logins.into_iter().partition::<Vec<_>, _>(|login| !generations.contains(&login.generation) && reading.has_withdrawn(login.generation));
        Self { logins: former.into_iter().map(Login::end).chain(logins).collect(), ..self }
    }

    fn rotate(self) -> Self {
        let current = self.current().filter(|login| matches!(login.stage, Stage::Active(_)) && !self.uses.is_empty());
        let next = current.map(|login| Login::<E>::draw(&login.server, &self.terms, login.readers.as_ref()));
        Self { logins: self.logins.into_iter().chain(next).collect(), ..self }
    }

    fn revoke(self) -> Self { Self { permit: Permit::Revoked, uses: BTreeMap::new(), logins: self.logins.into_iter().map(Login::end).collect(), ..self } }

    fn restore(self, is_offered: bool) -> Self { Self { permit: if is_offered { Permit::Offered } else { Permit::Withdrawn }, ..self } }
}

// --- [GRANTS]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Grant<E: Exchange> {
    identity: Uuid,
    rotation: Option<Uuid>,
    #[serde_as(as = "Vec<(_, _)>")]
    leases: BTreeMap<(Uuid, E::Environment), Lease<E>>,
}

impl<E: Exchange> Grant<E> {
    const fn new(identity: Uuid) -> Self { Self { identity, rotation: None, leases: BTreeMap::new() } }

    pub fn leases(&self) -> impl Iterator<Item = (&E::Environment, Uuid, &Lease<E>)> { self.leases.iter().map(|((revision, consumer), lease)| (consumer, *revision, lease)) }

    fn offered<'offers>(&self, object: &E::Address, offers: &'offers [Offer<E>]) -> Result<BTreeMap<(Uuid, E::Environment), &'offers E::Terms>, serde_json::Error> {
        let offered = offers.iter().filter(|offer| offer.object == *object).map(|Offer { terms, consumers, .. }| {
            let revision = Uuid::new_v5(&self.identity, Fingerprint::of(terms)?.to_string().as_bytes());
            Ok(consumers.iter().map(move |consumer| ((revision, consumer.clone()), terms)))
        });
        offered.flatten_ok().collect()
    }

    fn contracts(&self, object: &E::Address, home: Option<&Home<E>>, former: &Publication<E>) -> Result<Vec<(Uuid, Contract<E>)>, StateFailure> {
        let revisions = self.leases.iter().chunk_by(|((revision, _), lease)| (*revision, &lease.terms));
        let contracts = revisions.into_iter().map(|((revision, terms), leases)| {
            let published = former.contracts.get(&revision);
            let admitted = leases.map(|((_, consumer), lease)| {
                let sealed = published.and_then(|contract| contract.consumers.get(consumer)?.issued());
                let issued = lease.published(|login| login.supply(home, former)).map(|(login, supply)| login.issued(supply, sealed)).transpose()?;
                Ok(lease.admission(issued).map(|admission| (consumer.clone(), admission)))
            });
            let consumers = admitted.filter_map(Result::transpose).collect::<Result<BTreeMap<_, _>, StateFailure>>()?;
            Ok((revision, Contract { identity: self.identity, object: object.clone(), terms: terms.clone(), consumers }))
        });
        contracts.filter_ok(|(_, contract)| !contract.consumers.is_empty()).collect()
    }

    // --- [TRANSITIONS]

    fn observe(self, object: &E::Address, reading: &Reading<E>, lending: &Lending<E>) -> Result<Option<Self>, StateFailure> {
        let offered = self.offered(object, &lending.offers)?;
        let server = lending.homes.get(object).map(|home| &home.server);
        let revoked = self.leases.iter().filter(|(_, lease)| lease.permit == Permit::Revoked).map(|((_, consumer), _)| consumer.clone());
        let revoked = revoked.filter(|consumer| offered.keys().any(|(_, to)| to == consumer)).collect::<BTreeSet<_>>();
        let opened = offered.iter().filter(|(key, _)| !self.leases.contains_key(*key)).map(|(key, terms)| (key.clone(), Lease::<E>::new(terms))).collect::<Vec<_>>();
        let leases = self.leases.into_iter().chain(opened).filter_map(|(key, lease)| {
            let permit = match (revoked.contains(&key.1), offered.contains_key(&key)) {
                (true, _) => Permit::Revoked,
                (false, true) => Permit::Offered,
                (false, false) => Permit::Withdrawn,
            };
            Lease { permit, ..lease }.observe(&key, server, reading).map(|lease| (key, lease))
        });
        let leases = leases.collect::<BTreeMap<_, _>>();
        Ok((!leases.is_empty()).then_some(Self { leases, ..self }))
    }

    fn rotate(self, rotation: Uuid) -> Self {
        match self.rotation {
            Some(last) if last == rotation => self,
            Some(_) | None => Self { rotation: Some(rotation), ..self.map(Lease::rotate) },
        }
    }

    fn change(self, concerns: impl Fn(&E::Environment, &Lease<E>) -> bool, change: impl Fn(Lease<E>) -> Lease<E>) -> Option<Self> {
        let (concerned, others) = self.leases.into_iter().partition::<BTreeMap<_, _>, _>(|((_, of), lease)| concerns(of, lease));
        (!concerned.is_empty()).then(|| Self { leases: others.into_iter().chain(concerned.into_iter().map(|(key, lease)| (key, change(lease)))).collect(), ..self })
    }

    fn map(self, change: impl Fn(Lease<E>) -> Lease<E>) -> Self { Self { leases: self.leases.into_iter().map(|(key, lease)| (key, change(lease))).collect(), ..self } }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", transparent)]
pub struct Ledger<E: Exchange> {
    #[serde_as(as = "Vec<(_, _)>")]
    pub grants: BTreeMap<E::Address, Grant<E>>,
}

impl<E: Exchange> Default for Ledger<E> {
    fn default() -> Self { Self { grants: BTreeMap::new() } }
}

impl<E: Exchange> Ledger<E> {
    #[must_use]
    pub fn consumers(&self, Lending { scope, offers, .. }: &Lending<E>) -> BTreeSet<E::Environment> {
        let leased = self.grants.iter().filter(|(object, _)| scope.writes(*object)).flat_map(|(_, grant)| grant.leases()).map(|(consumer, ..)| consumer);
        leased.chain(offers.iter().filter(|offer| scope.writes(&offer.object)).flat_map(|offer| &offer.consumers)).cloned().collect()
    }

    #[must_use]
    pub fn offers(&self) -> Vec<Offer<E>> {
        let leases = self.grants.iter().flat_map(|(object, grant)| grant.leases().map(move |(consumer, _, lease)| (object, consumer, lease)));
        let standing = leases.filter(|(.., lease)| lease.permit != Permit::Withdrawn);
        standing.map(|(object, consumer, lease)| Offer { object: object.clone(), terms: lease.terms.clone(), consumers: BTreeSet::from([consumer.clone()]) }).collect()
    }

    // --- [TRANSITIONS]

    pub fn observe(self, reading: &Reading<E>, lending: &Lending<E>) -> Result<Self, StateFailure> {
        let Lending { scope, offers, .. } = lending;
        let known = self.grants.values().map(|grant| grant.identity).collect::<BTreeSet<_>>();
        let (lent, others) = self.grants.into_iter().partition::<BTreeMap<_, _>, _>(|(object, _)| scope.writes(object));
        let opened = offers.iter().map(|offer| &offer.object).filter(|object| scope.writes(*object) && !lent.contains_key(*object));
        let opened = opened.map(|object| (object.clone(), Grant::new(reading.identity(object, &known).unwrap_or_else(Uuid::new_v4)))).collect::<BTreeMap<_, _>>();
        let observed = lent.into_iter().chain(opened).map(|(object, grant)| Ok(grant.observe(&object, reading, lending)?.map(|grant| (object, grant))));
        let observed = observed.filter_map(Result::transpose).collect::<Result<Vec<_>, StateFailure>>()?;
        Ok(Self { grants: others.into_iter().chain(observed).collect() })
    }

    #[must_use]
    pub fn rotate(mut self, object: &E::Address, rotation: Uuid) -> Self {
        let rotated = self.grants.remove_entry(object).map(|(object, grant)| (object, grant.rotate(rotation)));
        self.grants.extend(rotated);
        self
    }

    #[must_use]
    pub fn revoke(self, object: &E::Address, consumer: &E::Environment) -> Option<Self> { self.change(object, |of, _| of == consumer, Lease::revoke) }

    #[must_use]
    pub fn restore(self, object: &E::Address, consumer: &E::Environment, is_offered: impl Fn(&E::Terms) -> bool) -> Option<Self> {
        self.change(
            object,
            |of, lease| of == consumer && lease.permit == Permit::Revoked,
            |lease| {
                let is_offered = is_offered(&lease.terms);
                lease.restore(is_offered)
            },
        )
    }

    fn change(mut self, object: &E::Address, concerns: impl Fn(&E::Environment, &Lease<E>) -> bool, change: impl Fn(Lease<E>) -> Lease<E>) -> Option<Self> {
        let (object, grant) = self.grants.remove_entry(object)?;
        self.grants.insert(object, grant.change(concerns, change)?);
        Some(self)
    }

    #[must_use]
    pub fn vacate(self, is_gone: impl Fn(&E::Server) -> bool) -> Self { self.retain(|login| (!is_gone(&login.server)).then_some(login)) }

    pub(super) fn settle(self, performed: Vec<Task<E>>) -> Self {
        let performed = performed.into_iter().map(|task| (task.generation, task)).collect::<BTreeMap<_, _>>();
        self.retain(|login| login.settle(&performed))
    }

    fn retain(self, retained: impl Fn(Login<E>) -> Option<Login<E>>) -> Self {
        let grants = self.grants.into_iter().map(|(object, grant)| {
            let grant = grant.map(|lease| Lease { logins: lease.logins.into_iter().filter_map(&retained).collect(), ..lease });
            (object, grant)
        });
        Self { grants: grants.collect() }
    }

    // --- [PUBLICATIONS]

    pub(super) fn publication(&self, former: Publication<E>, Lending { scope, homes, .. }: &Lending<E>) -> Result<Publication<E>, StateFailure> {
        let lent = self.grants.iter().filter(|(object, _)| scope.writes(*object)).map(|(object, grant)| grant.contracts(object, homes.get(object), &former));
        let lent = lent.flatten_ok().collect::<Result<Vec<_>, _>>()?;
        let others = former.contracts.into_iter().filter(|(_, contract)| !scope.writes(&contract.object));
        Ok(Publication { contracts: others.chain(lent).collect(), ..former })
    }

    // --- [TASKS]

    pub(super) fn tasks(&self, scope: &Scope) -> Vec<Task<E>> {
        let leases = self.grants.iter().filter(|(object, _)| scope.writes(*object)).flat_map(|(object, grant)| grant.leases().map(move |(consumer, _, lease)| (object, consumer, lease)));
        let tasks = leases.flat_map(|(object, consumer, lease)| {
            lease.logins.iter().filter_map(move |login| {
                let effect = lease.effect(login)?;
                let Login { generation, server, credential, .. } = login.clone();
                Some(Task { generation, effect, object: object.clone(), consumer: consumer.clone(), terms: lease.terms.clone(), server, credential })
            })
        });
        tasks.collect()
    }
}

// --- [TASKS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect<D> {
    Issue(D),
    End,
}

#[derive(Debug, Clone)]
pub struct Task<E: Exchange> {
    pub mut(self) generation: Uuid,
    pub mut(self) effect: Effect<E::Demand>,
    pub mut(self) object: E::Address,
    pub mut(self) consumer: E::Environment,
    pub mut(self) terms: E::Terms,
    pub mut(self) server: E::Server,
    pub credential: E::Credential,
}
