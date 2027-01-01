use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;

use super::reading::Receipt;
use super::{Declaration, Exchange};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Contract<E: Exchange> {
    pub(super) identity: Uuid,
    pub object: E::Address,
    pub terms: E::Terms,
    pub permit: Permit,
    pub(super) issued: Option<Issued<E>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Permit {
    Offered,
    Withdrawn,
    Revoked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub(super) struct Issued<E: Exchange> {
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
    pub taken: Option<BTreeSet<Uuid>>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub yields: bool,
}

impl<E: Exchange> Use<E> {
    pub(super) fn joined(self, former: &Self) -> Self { Self { on: &self.on | &former.on, ..self }.taking(former.taken.clone()) }
    pub(super) fn taking(self, taken: Option<BTreeSet<Uuid>>) -> Self { Self { taken: self.taken.into_iter().chain(taken).reduce(|one, other| &one | &other), ..self } }
}

// --- [PUBLICATIONS]

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub(super) struct Publication<E: Exchange> {
    pub readers: Option<Readers>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub hosts: BTreeMap<E::Target, E::Host>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub contracts: BTreeMap<(Uuid, E::Environment), Contract<E>>,
    #[serde_as(as = "Vec<(_, _)>")]
    pub uses: BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>>,
}

impl<E: Exchange> Publication<E> {
    pub(super) const fn is_empty(&self) -> bool { self.contracts.is_empty() && self.uses.is_empty() }
    pub(super) fn issued(&self) -> impl Iterator<Item = &Issued<E>> { self.contracts.values().filter_map(|contract| contract.issued.as_ref()) }

    pub(super) fn using(self, declaration: &Declaration<E>) -> Self {
        let others = self.uses.into_iter().filter(|((program, _), _)| !declaration.scope.writes(program));
        Self { uses: others.chain(declaration.owned().map(|(key, used)| (key.clone(), used.clone()))).collect(), ..self }
    }

    pub(super) fn announcing(self, uses: BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>>) -> Self {
        let both = self.uses.into_iter().merge_join_by(uses, |(former, _), (announced, _)| former.cmp(announced));
        Self { uses: both.map(|used| used.reduce(|(key, former), (_, announced)| (key, announced.joined(&former)))).collect(), ..self }
    }

    pub(super) fn resupplied(self, supply: impl Fn(&E::Address, &E::Supply) -> Option<E::Supply>) -> Self {
        let contracts = self.contracts.into_iter().map(|(key, contract)| {
            let issued = contract.issued.map(|issued| Issued { supply: supply(&contract.object, &issued.supply).unwrap_or(issued.supply), ..issued });
            (key, Contract { issued, ..contract })
        });
        Self { contracts: contracts.collect(), ..self }
    }

    pub(super) fn renamed(self, current: impl Fn(&E::Address) -> E::Address) -> Self {
        let contracts = self.contracts.into_iter().map(|(key, contract)| (key, Contract { object: current(&contract.object), ..contract })).collect();
        let (unchanged, former) = self.uses.into_iter().partition::<BTreeMap<_, _>, _>(|((program, _), _)| current(program) == *program);
        let uses = former.into_iter().map(|((program, contract), used)| ((current(&program), contract), used)).collect();
        Self { contracts, uses, ..self }.announcing(unchanged)
    }
}

impl<E: Exchange> Default for Publication<E> {
    fn default() -> Self { Self { readers: None, hosts: BTreeMap::new(), contracts: BTreeMap::new(), uses: BTreeMap::new() } }
}
