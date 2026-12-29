use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::grant::{Grant, Terms};
use zirbana::reference::EnvironmentAddress;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Granted {
    pub identity: Uuid,
    pub offers: BTreeMap<Uuid, Offer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Offer {
    pub terms: Terms,
    pub consumers: BTreeMap<EnvironmentAddress, Permit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum Permit {
    Offered,
    Withdrawn,
}

impl Granted {
    pub(crate) fn withdrawn(mut self) -> Self {
        let permits = self.offers.values_mut().flat_map(|offer| offer.consumers.values_mut());
        permits.filter(|permit| **permit == Permit::Offered).for_each(|permit| *permit = Permit::Withdrawn);
        self
    }

    pub(crate) fn offered<'grant>(self, grants: impl IntoIterator<Item = &'grant Grant>) -> Result<Self, serde_json::Error> {
        grants.into_iter().map(|grant| (grant, grant.terms())).try_fold(self.withdrawn(), |mut granted, (grant, terms)| {
            let revision = Uuid::new_v5(&granted.identity, &serde_json::to_vec(&terms)?);
            let offer = granted.offers.entry(revision).or_insert_with(|| Offer { terms, consumers: BTreeMap::new() });
            offer.consumers.extend(grant.to.iter().map(|consumer| (consumer.clone(), Permit::Offered)));
            Ok(granted)
        })
    }

    pub(crate) fn retained(mut self, is_used: impl Fn(Uuid, &EnvironmentAddress) -> bool) -> Option<Self> {
        self.offers.iter_mut().for_each(|(&revision, offer)| offer.consumers.retain(|consumer, permit| *permit == Permit::Offered || is_used(revision, consumer)));
        self.offers.retain(|_, offer| !offer.consumers.is_empty());
        (!self.offers.is_empty()).then_some(self)
    }
}
