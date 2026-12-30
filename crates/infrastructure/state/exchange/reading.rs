use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::publication::{Admission, Contract, ContractId, Holding, Issued, Publication, Use};
use super::{Borrowing, Exchange, Participant};
use crate::errors::StateFailure;
use crate::records::{Address, Fingerprint};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ABSENCE]

#[derive(Debug, Clone, thiserror::Error)]
pub enum Absence {
    #[error("its owner does not offer it to this environment")]
    Ungranted,
    #[error("its owner now offers it at revision {revision}")]
    Superseded { revision: Uuid },
    #[error("its owner withdrew it, and this program did not use it before")]
    Withdrawn,
    #[error("its owner revoked the access of this environment")]
    Revoked,
    #[error("its owner has not issued a login yet")]
    Unissued,
    #[error("its owner seals logins, and this environment publishes no readers. Give this environment a state key")]
    Unsealed,
    #[error("this deployment did not announce that the program uses it")]
    Unannounced,
    #[error("what its owner offers could not be read")]
    Unread(#[source] Arc<StateFailure>),
}

impl From<StateFailure> for Absence {
    fn from(value: StateFailure) -> Self { Self::Unread(Arc::new(value)) }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{contract} cannot be used")]
pub struct Refusal<A: Address> {
    pub contract: ContractId<A>,
    #[source]
    pub absence: Absence,
}

// --- [IMPORTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub generation: Uuid,
    pub supply: Fingerprint,
}

#[derive(Debug)]
pub struct Import<'reading, E: Exchange> {
    pub contract: &'reading Contract<E>,
    pub supply: &'reading E::Supply,
    pub credential: E::Credential,
    pub receipt: Receipt,
}

#[derive(Debug, Clone)]
pub struct Connection<E: Exchange> {
    pub mut(self) supply: E::Supply,
    pub mut(self) credential: E::Credential,
    pub mut(self) receipt: Receipt,
}

// --- [READINGS]

#[derive(Debug, Clone)]
pub(super) enum Answer<E: Exchange> {
    Published(Arc<Publication<E>>),
    Absent,
    Unread(Arc<StateFailure>),
}

impl<E: Exchange> Answer<E> {
    pub(super) fn published(&self) -> Option<&Publication<E>> {
        match self {
            Self::Published(publication) => Some(publication),
            Self::Absent | Self::Unread(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Reading<E: Exchange> {
    pub(super) participant: Participant<E>,
    pub(super) own: Answer<E>,
    pub(super) others: BTreeMap<E::Environment, Answer<E>>,
    pub(super) at: Timestamp,
}

impl<E: Exchange> Reading<E> {
    pub fn hosts(&self, of: &E::Environment) -> Result<&BTreeMap<E::Target, E::Host>, Absence> { self.publication(of).map(|publication| &publication.hosts) }

    pub(super) fn publication(&self, of: &E::Environment) -> Result<&Publication<E>, Absence> {
        match self.others.get(of).or_else(|| (*of == self.participant.environment).then_some(&self.own)) {
            Some(Answer::Published(publication)) => Ok(publication),
            Some(Answer::Unread(failure)) => Err(Absence::Unread(Arc::clone(failure))),
            Some(Answer::Absent) | None => Err(Absence::Ungranted),
        }
    }

    // --- [PRODUCER]

    pub fn supplies(&self, object: &E::Address) -> impl Iterator<Item = (Uuid, &E::Supply)> {
        let contracts = self.own.published().into_iter().flat_map(|own| own.contracts.values()).filter(move |contract| contract.object == *object);
        contracts.flat_map(|contract| contract.consumers.values()).filter_map(Admission::issued).map(|issued| (issued.generation, &issued.supply))
    }

    pub(super) fn identity(&self, object: &E::Address, known: &BTreeSet<Uuid>) -> Option<Uuid> {
        self.own.published()?.contracts.values().find(|contract| contract.object == *object && !known.contains(&contract.identity)).map(|contract| contract.identity)
    }

    pub(super) fn has_withdrawn(&self, generation: Uuid) -> bool {
        match &self.own {
            Answer::Published(own) => own.issued().all(|issued| issued.generation != generation),
            Answer::Absent => true,
            Answer::Unread(_) => false,
        }
    }

    // --- [CONSUMER]

    pub fn offers(&self, producer: &E::Environment, object: &E::Address) -> Result<impl Iterator<Item = (ContractId<E::Environment>, &E::Terms)>, Absence> {
        let offered = self.publication(producer)?.contracts.iter().filter(move |(_, contract)| contract.object == *object && contract.is_offered_to(&self.participant.environment));
        Ok(offered.map(move |(&revision, contract)| (ContractId { producer: producer.clone(), revision }, &contract.terms)))
    }

    pub fn contracts(&self) -> impl Iterator<Item = (ContractId<E::Environment>, &Contract<E>, &Admission<E>)> {
        self.others.iter().filter_map(|(producer, answer)| Some((producer, answer.published()?))).flat_map(move |(producer, publication)| {
            publication.contracts.iter().filter_map(move |(&revision, contract)| {
                let admission = contract.consumers.get(&self.participant.environment)?;
                Some((ContractId { producer: producer.clone(), revision }, contract, admission))
            })
        })
    }

    pub fn uses(&self) -> impl Iterator<Item = (&E::Address, &ContractId<E::Environment>, &Use<E>)> {
        self.own.published().into_iter().flat_map(|own| &own.uses).map(|((program, contract), used)| (program, contract, used))
    }

    pub fn import(&self, program: &E::Address, contract: &ContractId<E::Environment>) -> Result<Import<'_, E>, Absence> {
        let (contract, issued) = self.admitted(contract, self.holding(program, contract).unwrap_or(&Holding::Awaited))?;
        Ok(Import { contract, supply: &issued.supply, credential: self.open(issued)?, receipt: issued.receipt()? })
    }

    fn holding(&self, program: &E::Address, contract: &ContractId<E::Environment>) -> Option<&Holding> {
        self.own.published()?.uses.get(&(program.clone(), contract.clone())).map(|used| &used.holding)
    }

    fn admitted(&self, id: &ContractId<E::Environment>, holding: &Holding) -> Result<(&Contract<E>, &Issued<E>), Absence> {
        let (publication, consumer) = (self.publication(&id.producer)?, &self.participant.environment);
        let contract = publication.contracts.get(&id.revision).ok_or(Absence::Ungranted)?;
        let superseded = |otherwise: Absence| {
            let next = publication.contracts.iter().find(|(_, other)| other.identity == contract.identity && other.is_offered_to(consumer));
            next.map_or(otherwise, |(&revision, _)| Absence::Superseded { revision })
        };
        let issued = match contract.consumers.get(consumer) {
            Some(Admission::Offered(Some(issued))) => Ok(issued),
            Some(Admission::Offered(None)) if publication.readers.is_some() && self.participant.readers.is_none() => Err(Absence::Unsealed),
            Some(Admission::Offered(None)) => Err(Absence::Unissued),
            Some(Admission::Withdrawn(issued)) => holding.is_taken().then_some(issued).ok_or_else(|| superseded(Absence::Withdrawn)),
            Some(Admission::Revoked) => Err(Absence::Revoked),
            None => Err(superseded(Absence::Ungranted)),
        };
        issued.map(|issued| (contract, issued))
    }

    fn open(&self, issued: &Issued<E>) -> Result<E::Credential, StateFailure> { issued.credential.open(self.participant.exchange.key.as_deref()) }

    // --- [ANNOUNCEMENTS]

    pub(super) fn taking(&self, borrowing: &Borrowing<E>) -> BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>> {
        let taking = borrowing.owned().map(|(key @ (program, contract), used)| {
            let holding = used.holding.joined(self.holding(program, contract).unwrap_or(&Holding::Awaited));
            let issued = self.admitted(contract, &holding).map_or(Holding::Awaited, |(_, issued)| Holding::Taken([issued.generation].into()));
            (key.clone(), Use { holding: holding.joined(&issued), ..used.clone() })
        });
        taking.collect()
    }

    pub(super) fn announces(&self, borrowing: &Borrowing<E>) -> bool {
        borrowing.owned().all(|((program, contract), _)| {
            let holding = self.holding(program, contract).unwrap_or(&Holding::Awaited);
            match self.admitted(contract, holding) {
                Ok((_, issued)) => holding.includes(issued.generation),
                Err(_) => true,
            }
        })
    }
}

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Announcement<E: Exchange>(pub(super) Reading<E>);

impl<E: Exchange> Announcement<E> {
    pub async fn supply<'contract>(
        &self,
        program: &E::Address,
        contracts: impl IntoIterator<Item = &'contract ContractId<E::Environment>>,
    ) -> Result<BTreeMap<ContractId<E::Environment>, Connection<E>>, Refusal<E::Environment>> {
        let contracts = contracts.into_iter().collect::<Vec<_>>();
        let others = self.0.participant.answers(contracts.iter().map(|contract| contract.producer.clone()).collect()).await;
        let current = Reading { others, ..self.0.clone() };
        let connections = contracts.into_iter().map(|contract| match self.connect(&current, program, contract) {
            Ok(connection) => Ok((contract.clone(), connection)),
            Err(absence) => Err(Refusal { contract: contract.clone(), absence }),
        });
        connections.collect()
    }

    fn connect(&self, current: &Reading<E>, program: &E::Address, contract: &ContractId<E::Environment>) -> Result<Connection<E>, Absence> {
        let Self(announced) = self;
        let holding = announced.holding(program, contract).ok_or(Absence::Unannounced)?;
        let issued = match current.admitted(contract, holding) {
            Ok((_, issued)) if holding.includes(issued.generation) => issued,
            Ok(_) | Err(Absence::Unread(_)) => announced.admitted(contract, holding)?.1,
            Err(absence) => return Err(absence),
        };
        Ok(Connection { supply: issued.supply.clone(), credential: announced.open(issued)?, receipt: issued.receipt()? })
    }
}
