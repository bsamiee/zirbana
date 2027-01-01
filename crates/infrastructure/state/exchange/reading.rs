use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::publication::{Contract, ContractId, Issued, Permit, Publication, Use};
use super::{Declaration, Exchange, Participant};
use crate::errors::StateFailure;
use crate::records::Fingerprint;

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub generation: Uuid,
    pub supply: Fingerprint,
}

#[derive(Debug, Clone)]
pub struct Connection<E: Exchange> {
    pub mut(self) terms: E::Terms,
    pub mut(self) supply: E::Supply,
    pub mut(self) credential: E::Credential,
    pub mut(self) receipt: Receipt,
}

#[derive(Debug, Clone)]
pub struct Reading<E: Exchange> {
    pub mut(in crate::exchange) participant: Participant<E>,
    pub(super) publications: BTreeMap<E::Environment, Result<Arc<Publication<E>>, Absence>>,
    pub(super) at: Timestamp,
}

impl<E: Exchange> Reading<E> {
    pub fn hosts(&self, of: &E::Environment) -> Result<&BTreeMap<E::Target, E::Host>, Absence> { self.publication(of).map(|publication| &publication.hosts) }
    pub(super) fn publication(&self, of: &E::Environment) -> Result<&Publication<E>, Absence> { self.publications.get(of).ok_or(Absence::Ungranted)?.as_deref().map_err(Absence::clone) }
    fn published(&self) -> Option<&Publication<E>> { self.publication(&self.participant.environment).ok() }

    // --- [PRODUCER]

    pub fn supplies(&self, object: &E::Address) -> impl Iterator<Item = (Uuid, &E::Supply)> {
        let contracts = self.published().into_iter().flat_map(|own| own.contracts.values()).filter(move |contract| contract.object == *object);
        contracts.filter_map(|contract| contract.issued.as_ref()).map(|issued| (issued.generation, &issued.supply))
    }

    pub(super) fn identity(&self, object: &E::Address, known: &BTreeSet<Uuid>) -> Option<Uuid> {
        self.published()?.contracts.values().find(|contract| contract.object == *object && !known.contains(&contract.identity)).map(|contract| contract.identity)
    }

    pub(super) fn has_withdrawn(&self, generation: Uuid) -> bool {
        match self.publication(&self.participant.environment) {
            Ok(own) => own.issued().all(|issued| issued.generation != generation),
            Err(absence) => !matches!(absence, Absence::Unread(_)),
        }
    }

    // --- [CONSUMER]

    pub fn contracts(&self, producer: &E::Environment) -> Result<impl Iterator<Item = (Uuid, &Contract<E>)>, Absence> {
        let contracts = self.publication(producer)?.contracts.iter().filter(move |((_, consumer), _)| *consumer == self.participant.environment);
        Ok(contracts.map(|((revision, _), contract)| (*revision, contract)))
    }

    pub fn uses(&self) -> impl Iterator<Item = (&E::Address, &ContractId<E::Environment>, &Use<E>)> {
        self.published().into_iter().flat_map(|own| &own.uses).map(|((program, contract), used)| (program, contract, used))
    }

    pub fn import(&self, program: &E::Address, contract: &ContractId<E::Environment>) -> Result<Connection<E>, Absence> {
        self.connect(self.admitted(contract, self.used(program, contract).is_some_and(|used| used.taken.is_some()))?)
    }

    pub(super) fn used(&self, program: &E::Address, contract: &ContractId<E::Environment>) -> Option<&Use<E>> { self.published()?.uses.get(&(program.clone(), contract.clone())) }

    fn admitted(&self, id: &ContractId<E::Environment>, is_taken: bool) -> Result<(&Contract<E>, &Issued<E>), Absence> {
        let (publication, environment) = (self.publication(&id.producer)?, &self.participant.environment);
        let superseded = |otherwise: Absence| {
            let identity = publication.contracts.iter().find(|((revision, _), _)| *revision == id.revision).map(|(_, contract)| contract.identity);
            let offered = self.contracts(&id.producer).ok().and_then(|mut contracts| contracts.find(|(_, contract)| contract.permit == Permit::Offered && Some(contract.identity) == identity));
            offered.map_or(otherwise, |(revision, _)| Absence::Superseded { revision })
        };
        let contract = publication.contracts.get(&(id.revision, environment.clone())).ok_or_else(|| superseded(Absence::Ungranted))?;
        let issued = match (contract.permit, &contract.issued) {
            (Permit::Revoked, _) => Err(Absence::Revoked),
            (Permit::Offered, Some(issued)) => Ok(issued),
            (Permit::Offered, None) if publication.readers.is_some() && self.participant.readers.is_none() => Err(Absence::Unsealed),
            (Permit::Offered, None) => Err(Absence::Unissued),
            (Permit::Withdrawn, Some(issued)) => is_taken.then_some(issued).ok_or_else(|| superseded(Absence::Withdrawn)),
            (Permit::Withdrawn, None) => Err(superseded(Absence::Ungranted)),
        };
        issued.map(|issued| (contract, issued))
    }

    fn connect(&self, (contract, issued): (&Contract<E>, &Issued<E>)) -> Result<Connection<E>, Absence> {
        let credential = issued.credential.open(self.participant.exchange.key.as_deref())?;
        Ok(Connection { terms: contract.terms.clone(), supply: issued.supply.clone(), credential, receipt: issued.receipt()? })
    }

    // --- [ANNOUNCEMENTS]

    pub async fn supply(&self, program: &E::Address, contract: &ContractId<E::Environment>) -> Result<Connection<E>, Absence> {
        let taken = self.used(program, contract).ok_or(Absence::Unannounced)?.taken.as_ref();
        let publications = BTreeMap::from([(contract.producer.clone(), self.participant.answer(&contract.producer).await)]);
        let current = Self { publications, ..self.clone() };
        self.connect(match current.admitted(contract, taken.is_some()) {
            Ok((contract, issued)) if taken.is_some_and(|taken| taken.contains(&issued.generation)) => (contract, issued),
            Ok(_) | Err(Absence::Unread(_)) => self.admitted(contract, taken.is_some())?,
            Err(absence) => return Err(absence),
        })
    }

    pub(super) fn taking(&self, declaration: &Declaration<E>) -> BTreeMap<(E::Address, ContractId<E::Environment>), Use<E>> {
        let taking = declaration.owned().map(|(key @ (program, contract), used)| {
            let used = used.clone().taking(self.used(program, contract).and_then(|held| held.taken.clone()));
            let issued = self.admitted(contract, used.taken.is_some()).ok().map(|(_, issued)| [issued.generation].into());
            (key.clone(), used.taking(issued))
        });
        taking.collect()
    }
}
