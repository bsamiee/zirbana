use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;

use super::reading::Receipt;
use super::{Borrowing, Exchange};
use crate::encryption::{Readers, Sealed};
use crate::errors::StateFailure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTRACTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{producer}@{revision}")]
pub struct ContractId<A> {
    pub producer: A,
    pub revision: Uuid,
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Contract<E: Exchange> {
    pub identity: Uuid,
    pub object: E::Address,
    pub terms: E::Terms,
    #[serde_as(as = "Vec<(_, _)>")]
    pub consumers: BTreeMap<E::Environment, Admission<E>>,
}

impl<E: Exchange> Contract<E> {
    pub(super) fn is_offered_to(&self, consumer: &E::Environment) -> bool { matches!(self.consumers.get(consumer), Some(Admission::Offered(_))) }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", rename_all = "kebab-case")]
pub enum Admission<E: Exchange> {
    Offered(Option<Issued<E>>),
    Withdrawn(Issued<E>),
    Revoked,
}

impl<E: Exchange> Admission<E> {
    #[must_use]
    pub const fn issued(&self) -> Option<&Issued<E>> {
        match self {
            Self::Offered(issued) => issued.as_ref(),
            Self::Withdrawn(issued) => Some(issued),
            Self::Revoked => None,
        }
    }

    fn resupplied(self, supply: impl FnOnce(&E::Supply) -> Option<E::Supply>) -> Self {
        let resupplied = |issued: Issued<E>| Issued { supply: supply(&issued.supply).unwrap_or(issued.supply), ..issued };
        match self {
            Self::Offered(issued) => Self::Offered(issued.map(resupplied)),
            Self::Withdrawn(issued) => Self::Withdrawn(resupplied(issued)),
            Self::Revoked => Self::Revoked,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Issued<E: Exchange> {
    pub generation: Uuid,
    pub supply: E::Supply,
    pub credential: Sealed<E::Credential>,
}

impl<E: Exchange> Issued<E> {
    pub(super) fn receipt(&self) -> Result<Receipt, StateFailure> { Ok(Receipt { generation: self.generation, supply: E::fingerprint(&self.supply)? }) }
}

// --- [USES]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Use<E: Exchange> {
    pub on: BTreeSet<E::Target>,
    pub demand: E::Demand,
    pub holding: Holding,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub yields: bool,
}

impl<E: Exchange> Use<E> {
    fn joined(self, former: &Self) -> Self { Self { on: &self.on | &former.on, holding: self.holding.joined(&former.holding), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Holding {
    Awaited,
    Taken(BTreeSet<Uuid>),
}

impl Holding {
    #[must_use]
    pub const fn is_taken(&self) -> bool { matches!(self, Self::Taken(_)) }

    pub fn generations(&self) -> impl Iterator<Item = Uuid> {
        match self {
            Self::Awaited => None,
            Self::Taken(generations) => Some(generations),
        }
        .into_iter()
        .flatten()
        .copied()
    }

    pub(super) fn includes(&self, generation: Uuid) -> bool { self.generations().any(|taken| taken == generation) }

    pub(super) fn joined(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Awaited, Self::Awaited) => Self::Awaited,
            (Self::Taken(generations), Self::Awaited) | (Self::Awaited, Self::Taken(generations)) => Self::Taken(generations.clone()),
            (Self::Taken(generations), Self::Taken(others)) => Self::Taken(generations | others),
        }
    }
}

// --- [PUBLICATIONS]

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub(super) struct Publication<E: Exchange> {
    pub readers: Option<Readers>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub hosts: BTreeMap<E::Target, E::Host>,
    pub contracts: BTreeMap<Uuid, Contract<E>>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub uses: BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>>,
}

impl<E: Exchange> Default for Publication<E> {
    fn default() -> Self { Self { readers: None, hosts: BTreeMap::new(), contracts: BTreeMap::new(), uses: BTreeMap::new() } }
}

impl<E: Exchange> Publication<E> {
    pub(super) const fn is_empty(&self) -> bool { self.contracts.is_empty() && self.uses.is_empty() }

    pub(super) fn issued(&self) -> impl Iterator<Item = &Issued<E>> { self.contracts.values().flat_map(|contract| contract.consumers.values()).filter_map(Admission::issued) }

    pub(super) fn uses_of(&self, contract: &ContractId<E::Environment>) -> impl Iterator<Item = (&E::Address, &Use<E>)> {
        self.uses.iter().filter(move |((_, of), _)| of == contract).map(|((program, _), used)| (program, used))
    }

    // --- [CHANGES]

    pub(super) fn using(self, borrowing: &Borrowing<E>) -> Self {
        let others = self.uses.into_iter().filter(|((program, _), _)| !borrowing.scope.writes(program));
        Self { uses: others.chain(borrowing.owned().map(|(key, used)| (key.clone(), used.clone()))).collect(), ..self }
    }

    pub(super) fn announcing(self, uses: BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>>) -> Self {
        let joined = uses.into_iter().map(|(key, announced)| match self.uses.get(&key) {
            Some(former) => (key, announced.joined(former)),
            None => (key, announced),
        });
        let joined = joined.collect::<Vec<_>>();
        Self { uses: self.uses.into_iter().chain(joined).collect(), ..self }
    }

    pub(super) fn resupplied(self, supply: impl Fn(&E::Address, &E::Supply) -> Option<E::Supply>) -> Self {
        let contracts = self.contracts.into_iter().map(|(revision, contract)| {
            let Contract { identity, object, terms, consumers } = contract;
            let consumers = consumers.into_iter().map(|(consumer, admission)| (consumer, admission.resupplied(|former| supply(&object, former)))).collect();
            (revision, Contract { identity, object, terms, consumers })
        });
        Self { contracts: contracts.collect(), ..self }
    }

    pub(super) fn renamed(self, current: impl Fn(&E::Address) -> E::Address) -> Self {
        let contracts = self.contracts.into_iter().map(|(revision, contract)| (revision, Contract { object: current(&contract.object), ..contract })).collect();
        let (unchanged, former) = self.uses.into_iter().partition::<BTreeMap<_, _>, _>(|((program, _), _)| current(program) == *program);
        let uses = former.into_iter().map(|((program, contract), used)| ((current(&program), contract), used)).collect();
        Self { contracts, uses, ..self }.announcing(unchanged)
    }
}
