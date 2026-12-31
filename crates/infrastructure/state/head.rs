use core::time::Duration;
use std::collections::BTreeSet;

use jiff::Timestamp;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use uuid::Uuid;

use crate::encryption::Vault;
use crate::records::Fingerprint;
use crate::scope::{Holder, Scope, Subtree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head<S = Stage> {
    pub lineage: Vec<Uuid>,
    pub vault: Option<Vault>,
    pub stage: S,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Stage {
    Active(Active),
    Arriving { from: String, holder: Holder, of: Fingerprint, contents: Option<Contents> },
    Moved { to: String },
    Removed { since: Option<Timestamp>, lasts: Duration },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Active {
    pub claims: Vec<ClaimRecord>,
    pub contents: Option<Contents>,
    pub departures: Vec<Uuid>,
    #[serde(skip)]
    pub superseded: Superseded,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Contents {
    Checkpoint(Uuid),
    Plain(serde_json::Value),
    Sealed(#[serde_as(as = "Base64")] Vec<u8>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Superseded {
    pub ended: BTreeSet<Uuid>,
    pub listed: Vec<Path>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimRecord {
    pub id: Uuid,
    pub ended: bool,
    pub holder: Holder,
    pub scope: Scope,
    pub covers_children: bool,
    pub compacted: u64,
}

impl ClaimRecord {
    pub(crate) fn new(holder: &Holder, scope: Scope, covers_children: bool) -> Self { Self { id: Uuid::new_v4(), ended: false, holder: holder.clone(), scope, covers_children, compacted: 0 } }
}

impl From<Head<Active>> for Head {
    fn from(Head { lineage, vault, stage }: Head<Active>) -> Self { Self { lineage, vault, stage: Stage::Active(stage) } }
}

impl Head {
    pub(crate) fn claims(&self) -> &[ClaimRecord] {
        match &self.stage {
            Stage::Active(active) => &active.claims,
            Stage::Arriving { .. } | Stage::Moved { .. } | Stage::Removed { .. } => &[],
        }
    }

    pub(crate) const fn contents(&self) -> Option<&Contents> {
        match &self.stage {
            Stage::Active(Active { contents, .. }) | Stage::Arriving { contents, .. } => contents.as_ref(),
            Stage::Moved { .. } | Stage::Removed { .. } => None,
        }
    }

    pub(crate) fn claimed_by(&self, claim: Uuid) -> Option<Head<Active>> {
        match &self.stage {
            Stage::Active(stage) if stage.record(claim).is_some_and(|record| !record.ended) => Some(Head { lineage: self.lineage.clone(), vault: self.vault.clone(), stage: stage.clone() }),
            Stage::Active(_) | Stage::Arriving { .. } | Stage::Moved { .. } | Stage::Removed { .. } => None,
        }
    }

    pub(crate) const fn is_removed(&self) -> bool { matches!(self.stage, Stage::Removed { .. }) }

    pub(crate) const fn is_moved(&self) -> bool { matches!(self.stage, Stage::Moved { .. }) }
}

impl Active {
    pub(crate) fn ended(&self) -> BTreeSet<Uuid> { self.claims.iter().filter(|record| record.ended).map(|record| record.id).collect() }

    pub(crate) fn record(&self, claim: Uuid) -> Option<&ClaimRecord> { self.claims.iter().find(|record| record.id == claim) }

    pub(crate) fn rivals<'head>(&'head self, scope: &'head Scope) -> impl Iterator<Item = (&'head ClaimRecord, &'head Subtree)> {
        self.claims.iter().filter(|record| !record.ended).filter_map(|record| Some((record, scope.conflict(&record.scope)?)))
    }

    pub(crate) const fn is_blank(&self) -> bool { self.claims.is_empty() && self.contents.is_none() }

    pub(crate) fn folded(&self, contents: Option<Contents>) -> Self {
        let claims = self.claims.iter().filter(|record| !record.ended).cloned().collect();
        Self { claims, contents, departures: self.departures.clone(), ..Self::default() }
    }
}

// --- [TRANSITIONS]

impl Head<Active> {
    pub(crate) fn new() -> Self { Self { lineage: vec![Uuid::new_v4()], vault: None, stage: Active::default() } }

    pub(crate) fn registered(mut self, record: ClaimRecord) -> Self {
        self.stage.claims.push(record);
        self
    }

    pub(crate) fn narrowed(self, claim: Uuid, scope: &Scope, compacted: u64) -> Self {
        self.map_claims(|record| Some(if record.id == claim { ClaimRecord { scope: scope.clone(), compacted, ..record } } else { record }))
    }

    pub(crate) fn ending(self, ended: &BTreeSet<Uuid>) -> Self { self.map_claims(|record| Some(ClaimRecord { ended: record.ended || ended.contains(&record.id), ..record })) }

    pub(crate) fn without(self, claim: Uuid) -> Self { self.map_claims(|record| (record.id != claim).then_some(record)) }

    pub(crate) fn holding(self, contents: Contents) -> Self { Self { stage: Active { contents: Some(contents), ..self.stage }, ..self } }

    pub(crate) fn departing(mut self, claim: Uuid) -> Self {
        self.stage.departures.push(claim);
        self
    }

    pub(crate) fn moved(&self, claim: Uuid, to: String) -> Head { Head { lineage: self.relocated(claim), vault: self.vault.clone(), stage: Stage::Moved { to } } }

    pub(crate) fn reset(self) -> Self {
        let stage = Active { departures: self.stage.departures, ..Active::default() };
        Self { lineage: [self.lineage, vec![Uuid::new_v4()]].concat(), vault: None, stage }
    }

    pub(crate) fn relocated(&self, claim: Uuid) -> Vec<Uuid> { [self.lineage.as_slice(), &[claim]].concat() }

    fn map_claims(self, change: impl FnMut(ClaimRecord) -> Option<ClaimRecord>) -> Self {
        let claims = self.stage.claims.into_iter().filter_map(change).collect();
        Self { stage: Active { claims, ..self.stage }, ..self }
    }
}
