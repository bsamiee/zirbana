use core::time::Duration;
use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use uuid::Uuid;

use crate::encryption::{DataKey, Sealed};
use crate::records::Fingerprint;
use crate::scope::{Holder, Scope, Subtree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    pub lineage: Vec<Uuid>,
    pub vault: Option<Sealed<DataKey>> = None,
    pub claims: Vec<ClaimRecord> = Vec::new(),
    pub contents: Option<Contents> = None,
    pub departures: Vec<Uuid> = Vec::new(),
    pub stage: Stage = Stage::Active,
    pub clearing: Option<Clearing> = None,
}

impl Head {
    pub(crate) fn new() -> Self { Self { lineage: vec![Uuid::new_v4()], .. } }

    pub(crate) fn live(&self) -> impl Iterator<Item = &ClaimRecord> { self.claims.iter().filter(|record| !record.has_ended) }
    pub(crate) fn claim(&self, id: Uuid) -> Option<&ClaimRecord> { self.live().find(|record| record.id == id) }

    pub(crate) fn rivals<'head>(&'head self, scope: &'head Scope) -> impl Iterator<Item = (&'head ClaimRecord, &'head Subtree)> {
        self.live().filter_map(|record| Some((record, scope.conflict(&record.scope)?)))
    }

    pub(crate) const fn is_blank(&self) -> bool { self.contents.is_none() && self.claims.is_empty() }
    pub(crate) const fn is_moved(&self) -> bool { matches!(self.stage, Stage::Moved { .. }) }
    pub(crate) const fn is_removed(&self) -> bool { matches!(self.stage, Stage::Removed) }

    pub(crate) fn relocated(&self, attempt: Uuid) -> Vec<Uuid> { [self.lineage.as_slice(), &[attempt]].concat() }

    pub(crate) fn ending(self, claims: &BTreeSet<Uuid>) -> Self {
        Self { claims: self.claims.into_iter().map(|record| ClaimRecord { has_ended: record.has_ended || claims.contains(&record.id), ..record }).collect(), ..self }
    }

    pub(crate) fn without(self, claim: Uuid) -> Self { Self { claims: self.claims.into_iter().filter(|record| record.id != claim).collect(), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Stage {
    Active,
    Arriving { from: String, holder: Holder, of: Fingerprint },
    Moved { to: String },
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Clearing {
    pub began: Option<Timestamp>,
    pub lasts: Duration,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Contents {
    Checkpoint(Uuid),
    Plain(serde_json::Value),
    Sealed(#[serde_as(as = "Base64")] Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimRecord {
    pub id: Uuid,
    pub holder: Holder,
    pub scope: Scope,
    pub covers_children: bool = false,
    pub compacted: usize = 0,
    pub has_ended: bool = false,
}
