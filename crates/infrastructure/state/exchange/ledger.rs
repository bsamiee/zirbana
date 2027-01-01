use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;

use super::publication::{Contract, ContractId, Issued, Permit, Publication, Use};
use super::reading::Reading;
use super::{Declaration, Exchange, Home, Offer};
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

    fn is_known_only_to(&self, readers: Option<&Readers>) -> bool { readers.is_none_or(|readers| self.readers.as_ref().is_some_and(|former| former.is_subset(readers))) }

    fn issued(&self, home: Option<&Home<E>>, former: &Publication<E>) -> Option<Result<Issued<E>, StateFailure>> {
        let former = former.issued().find(|issued| issued.generation == self.generation);
        let observed = home.filter(|home| home.server == self.server).and_then(|home| home.supply.as_ref());
        let supply = observed.or(former.map(|issued| &issued.supply))?.clone();
        let sealed = former.map(|issued| &issued.credential).filter(|sealed| sealed.readers() == self.readers.as_ref());
        let credential = sealed.map_or_else(|| Sealed::new(&self.credential, self.readers.clone()), |sealed| Ok(sealed.clone()));
        Some(credential.map(|credential| Issued { generation: self.generation, supply, credential }))
    }

    fn end(self) -> Self { Self { stage: Stage::Ending, ..self } }
}

// --- [LEASES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Lease<E: Exchange> {
    identity: Uuid,
    rotation: Option<Uuid>,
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
    pub fn demand(&self) -> E::Demand { self.uses.values().map(|used| used.demand.clone()).sum() }

    pub fn holds_former(&self) -> bool {
        let current = self.current().map(|login| login.generation);
        self.uses.values().flat_map(|used| &used.taken).flatten().any(|generation| Some(*generation) != current)
    }

    pub fn sources(&self) -> impl Iterator<Item = (&E::Target, &E::Host)> { self.reached(|_| !self.logins.is_empty()) }
    pub fn holders(&self, generation: Uuid) -> impl Iterator<Item = (&E::Target, &E::Host)> { self.reached(move |used| used.taken.as_ref().is_none_or(|taken| taken.contains(&generation))) }

    fn new(identity: Uuid, rotation: Option<Uuid>, terms: &E::Terms) -> Self {
        Self { identity, rotation, terms: terms.clone(), permit: Permit::Offered, uses: BTreeMap::new(), hosts: BTreeMap::new(), logins: Vec::new(), unused: None }
    }

    fn reached(&self, concerns: impl Fn(&Use<E>) -> bool) -> impl Iterator<Item = (&E::Target, &E::Host)> {
        self.hosts.iter().filter(move |(target, _)| self.uses.values().any(|used| concerns(used) && used.on.contains(*target)))
    }

    fn current(&self) -> Option<&Login<E>> { self.logins.iter().rfind(|login| login.stage != Stage::Ending) }

    fn effect(&self, login: &Login<E>) -> Option<Effect<E::Demand>> {
        let demand = (!self.uses.is_empty()).then(|| self.demand());
        match &login.stage {
            Stage::Issuing => demand.map(Effect::Issue),
            Stage::Active(applied) => demand.filter(|demand| demand != applied).map(Effect::Issue),
            Stage::Ending => Some(Effect::End),
        }
    }

    fn observe(self, (_, revision, consumer): &(E::Address, Uuid, E::Environment), server: Option<&E::Server>, reading: &Reading<E>) -> Option<Self> {
        let observed = match reading.publication(consumer) {
            Ok(publication) if self.permit != Permit::Revoked => {
                let contract = ContractId { producer: reading.participant.environment.clone(), revision: *revision };
                let uses = publication.uses.iter().filter(|((_, of), used)| *of == contract && (self.permit == Permit::Offered || used.taken.is_some()));
                let uses = uses.map(|((program, _), used)| (program.clone(), used.clone())).collect();
                let is_sealable = publication.readers.is_some() || reading.participant.readers.is_none();
                Self { uses, hosts: publication.hosts.clone(), ..self }.renew(server.filter(|_| is_sealable), publication.readers.as_ref()).end_former(reading)
            }
            Ok(_) | Err(_) => self,
        };
        let unused = observed.uses.is_empty().then(|| observed.unused.unwrap_or(reading.at));
        (observed.permit != Permit::Withdrawn || !observed.logins.is_empty()).then_some(Self { unused, ..observed })
    }

    fn renew(self, server: Option<&E::Server>, readers: Option<&Readers>) -> Self {
        let may_renew = !self.uses.is_empty() && (self.permit == Permit::Offered || self.current().is_some());
        let Some(server) = server.filter(|_| may_renew) else { return self };
        let is_current = self.current().is_some_and(|login| login.server == *server && login.is_known_only_to(readers));
        let next = (!is_current).then(|| Login::<E>::draw(server, &self.terms, readers));
        let shared = |login: Login<E>| if login.is_known_only_to(readers) { Login { readers: readers.cloned(), ..login } } else { login };
        Self { logins: self.logins.into_iter().map(shared).chain(next).collect(), ..self }
    }

    fn end_former(self, reading: &Reading<E>) -> Self {
        let current = self.current().filter(|_| !self.uses.is_empty()).map(|login| login.generation);
        let held = self.uses.values().flat_map(|used| &used.taken).flatten().copied().chain(current).collect::<BTreeSet<_>>();
        self.map(|login| Some(if held.contains(&login.generation) || !reading.has_withdrawn(login.generation) { login } else { login.end() }))
    }

    fn rotate(self, rotation: Uuid) -> Self {
        let current = self.current().filter(|login| self.rotation != Some(rotation) && matches!(login.stage, Stage::Active(_)) && !self.uses.is_empty());
        let next = current.map(|login| Login::<E>::draw(&login.server, &self.terms, login.readers.as_ref()));
        Self { rotation: Some(rotation), logins: self.logins.into_iter().chain(next).collect(), ..self }
    }

    fn revoke(self) -> Self { Self { permit: Permit::Revoked, uses: BTreeMap::new(), ..self.map(|login| Some(login.end())) } }

    fn map(self, change: impl FnMut(Login<E>) -> Option<Login<E>>) -> Self { Self { logins: self.logins.into_iter().filter_map(change).collect(), ..self } }
}

// --- [LEDGERS]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", transparent)]
pub struct Ledger<E: Exchange> {
    #[serde_as(as = "Vec<(_, _)>")]
    pub leases: BTreeMap<(E::Address, Uuid, E::Environment), Lease<E>>,
}

impl<E: Exchange> Ledger<E> {
    pub const fn is_empty(&self) -> bool { self.leases.is_empty() }
    pub fn leases(&self) -> impl Iterator<Item = (&E::Address, &E::Environment, &Lease<E>)> { self.leases.iter().map(|((object, _, consumer), lease)| (object, consumer, lease)) }

    pub fn consumers(&self, Declaration { scope, offers, .. }: &Declaration<E>) -> BTreeSet<E::Environment> {
        let leased = self.leases().filter(|(object, ..)| scope.writes(*object)).map(|(_, consumer, _)| consumer);
        leased.chain(offers.iter().filter(|offer| scope.writes(&offer.object)).flat_map(|offer| &offer.consumers)).cloned().collect()
    }

    pub fn offers(&self) -> Vec<Offer<E>> {
        self.leases()
            .filter(|(.., lease)| lease.permit != Permit::Withdrawn)
            .map(|(object, consumer, lease)| Offer { object: object.clone(), terms: lease.terms.clone(), consumers: BTreeSet::from([consumer.clone()]) })
            .collect()
    }

    pub fn observe(self, reading: &Reading<E>, Declaration { scope, offers, homes, .. }: &Declaration<E>) -> Result<Self, StateFailure> {
        let known = self.leases.values().map(|lease| lease.identity).collect::<BTreeSet<_>>();
        let (lent, others) = self.leases.into_iter().partition::<BTreeMap<_, _>, _>(|((object, ..), _)| scope.writes(object));
        let opened = offers.iter().map(|offer| &offer.object).filter(|object| scope.writes(*object));
        let opened = opened.map(|object| (object, (reading.identity(object, &known).unwrap_or_else(Uuid::new_v4), None)));
        let objects = opened.chain(lent.iter().map(|((object, ..), lease)| (object, (lease.identity, lease.rotation)))).collect::<BTreeMap<_, _>>();
        let opening = offers.iter().filter_map(|offer| Some((offer, *objects.get(&offer.object)?))).map(|(Offer { object, terms, consumers }, (identity, rotation))| {
            let revision = Uuid::new_v5(&identity, Fingerprint::of(terms)?.to_string().as_bytes());
            Ok(consumers.iter().map(move |consumer| ((object.clone(), revision, consumer.clone()), Lease::<E>::new(identity, rotation, terms))))
        });
        let offered = opening.flatten_ok().collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
        let revoked = lent.iter().filter(|(_, lease)| lease.permit == Permit::Revoked).map(|((object, _, consumer), _)| (object.clone(), consumer.clone()));
        let revoked = revoked.filter(|revoked| offered.keys().any(|(object, _, consumer)| (object, consumer) == (&revoked.0, &revoked.1))).collect::<BTreeSet<_>>();
        let leases = offered.clone().into_iter().chain(lent).collect::<BTreeMap<_, _>>().into_iter().filter_map(|(key, lease)| {
            let permit = match (revoked.contains(&(key.0.clone(), key.2.clone())), offered.contains_key(&key)) {
                (true, _) => Permit::Revoked,
                (false, true) => Permit::Offered,
                (false, false) => Permit::Withdrawn,
            };
            let server = homes.get(&key.0).map(|home| &home.server);
            Lease { permit, ..lease }.observe(&key, server, reading).map(|lease| (key, lease))
        });
        Ok(Self { leases: others.into_iter().chain(leases).collect() })
    }

    pub fn rotate(self, object: &E::Address, rotation: Uuid) -> Self { self.map(|lent, _, lease| if lent == object { lease.rotate(rotation) } else { lease }) }
    pub fn revoke(self, object: &E::Address, consumer: &E::Environment) -> Option<Self> { self.change(object, |of, _| of == consumer, Lease::revoke) }

    pub fn restore(self, object: &E::Address, consumer: &E::Environment, is_offered: impl Fn(&E::Terms) -> bool) -> Option<Self> {
        let restored = |lease: Lease<E>| Lease { permit: if is_offered(&lease.terms) { Permit::Offered } else { Permit::Withdrawn }, ..lease };
        self.change(object, |of, lease| of == consumer && lease.permit == Permit::Revoked, restored)
    }

    pub fn vacate(self, is_gone: impl Fn(&E::Server) -> bool) -> Self { self.map(|_, _, lease| lease.map(|login| (!is_gone(&login.server)).then_some(login))) }

    pub(super) fn publication(&self, former: Publication<E>, Declaration { scope, homes, .. }: &Declaration<E>) -> Result<Publication<E>, StateFailure> {
        let lent = self.leases.iter().filter(|((object, ..), _)| scope.writes(object)).map(|((object, revision, consumer), lease)| {
            let mut active = lease.logins.iter().rev().filter(|login| !lease.uses.is_empty() && matches!(login.stage, Stage::Active(_)));
            let issued = active.find_map(|login| login.issued(homes.get(object), &former)).transpose()?;
            Ok(((*revision, consumer.clone()), Contract { identity: lease.identity, object: object.clone(), terms: lease.terms.clone(), permit: lease.permit, issued }))
        });
        let lent = lent.filter_ok(|(_, contract)| contract.permit != Permit::Withdrawn || contract.issued.is_some()).collect::<Result<Vec<_>, StateFailure>>()?;
        let others = former.contracts.into_iter().filter(|(_, contract)| !scope.writes(&contract.object));
        Ok(Publication { contracts: others.chain(lent).collect(), ..former })
    }

    pub(super) fn tasks(&self, scope: &Scope) -> Vec<Task<E>> {
        let tasks = self.leases().filter(|(object, ..)| scope.writes(*object)).flat_map(|(object, consumer, lease)| {
            lease.logins.iter().filter_map(move |login| {
                let effect = lease.effect(login)?;
                let Login { generation, server, credential, .. } = login.clone();
                Some(Task { generation, effect, object: object.clone(), consumer: consumer.clone(), terms: lease.terms.clone(), server, credential })
            })
        });
        tasks.collect()
    }

    pub(super) fn settle(self, performed: Vec<Task<E>>) -> Self {
        let performed = performed.into_iter().map(|task| (task.generation, task)).collect::<BTreeMap<_, _>>();
        let settled = |login: Login<E>| match performed.get(&login.generation) {
            Some(Task { effect: Effect::Issue(demand), credential, .. }) => Some(Login { credential: credential.clone(), stage: Stage::Active(demand.clone()), ..login }),
            Some(Task { effect: Effect::End, .. }) => None,
            None => Some(login),
        };
        self.map(|_, _, lease| lease.map(settled))
    }

    fn map(self, change: impl Fn(&E::Address, &E::Environment, Lease<E>) -> Lease<E>) -> Self {
        let changed = self.leases.into_iter().map(|(key, lease)| {
            let lease = change(&key.0, &key.2, lease);
            (key, lease)
        });
        Self { leases: changed.collect() }
    }

    fn change(self, object: &E::Address, concerns: impl Fn(&E::Environment, &Lease<E>) -> bool, change: impl Fn(Lease<E>) -> Lease<E>) -> Option<Self> {
        let is_concerned = self.leases().any(|(lent, of, lease)| lent == object && concerns(of, lease));
        is_concerned.then(|| self.map(|lent, of, lease| if lent == object && concerns(of, &lease) { change(lease) } else { lease }))
    }
}

impl<E: Exchange> Default for Ledger<E> {
    fn default() -> Self { Self { leases: BTreeMap::new() } }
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
