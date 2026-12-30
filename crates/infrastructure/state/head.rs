use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::encryption::Vault;
use crate::scope::{Holder, Scope, Subtree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head<S = Status> {
    pub lineage: Vec<Uuid>,
    pub vault: Option<Vault>,
    pub status: S,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Status {
    Active(Active),
    Arriving { from: String, holder: Holder, checkpoint: Option<Uuid> },
    Moved { to: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Active {
    pub claims: Vec<ClaimRecord>,
    pub checkpoint: Option<Uuid>,
    pub departures: Vec<Uuid>,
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
    fn from(Head { lineage, vault, status }: Head<Active>) -> Self { Self { lineage, vault, status: Status::Active(status) } }
}

impl Head {
    pub(crate) fn claims(&self) -> &[ClaimRecord] {
        match &self.status {
            Status::Active(active) => &active.claims,
            Status::Arriving { .. } | Status::Moved { .. } => &[],
        }
    }

    pub(crate) const fn checkpoint(&self) -> Option<Uuid> {
        match &self.status {
            Status::Active(Active { checkpoint, .. }) | Status::Arriving { checkpoint, .. } => *checkpoint,
            Status::Moved { .. } => None,
        }
    }

    pub(crate) fn claimed_by(&self, claim: Uuid) -> Option<Head<Active>> {
        match &self.status {
            Status::Active(status) if status.record(claim).is_some_and(|record| !record.ended) => Some(Head { lineage: self.lineage.clone(), vault: self.vault.clone(), status: status.clone() }),
            Status::Active(_) | Status::Arriving { .. } | Status::Moved { .. } => None,
        }
    }

    pub(crate) const fn is_plain(&self) -> bool { self.vault.is_none() && matches!(self.status, Status::Active(_)) }

    pub(crate) const fn is_moved(&self) -> bool { matches!(self.status, Status::Moved { .. }) }
}

impl Active {
    pub(crate) fn ended(&self) -> BTreeSet<Uuid> { self.claims.iter().filter(|record| record.ended).map(|record| record.id).collect() }

    pub(crate) fn record(&self, claim: Uuid) -> Option<&ClaimRecord> { self.claims.iter().find(|record| record.id == claim) }

    pub(crate) fn rivals<'head>(&'head self, scope: &'head Scope) -> impl Iterator<Item = (&'head ClaimRecord, &'head Subtree)> {
        self.claims.iter().filter(|record| !record.ended).filter_map(|record| Some((record, scope.conflict(&record.scope)?)))
    }
}

// --- [TRANSITIONS]

impl Head<Active> {
    pub(crate) fn new(vault: Option<Vault>) -> Self { Self { lineage: vec![Uuid::new_v4()], vault, status: Active::default() } }

    pub(crate) fn registered(mut self, record: ClaimRecord) -> Self {
        self.status.claims.push(record);
        self
    }

    pub(crate) fn narrowed(self, claim: Uuid, scope: &Scope, compacted: u64) -> Self {
        self.map_claims(|record| Some(if record.id == claim { ClaimRecord { scope: scope.clone(), compacted, ..record } } else { record }))
    }

    pub(crate) fn ending(self, ended: &BTreeSet<Uuid>) -> Self { self.map_claims(|record| Some(ClaimRecord { ended: record.ended || ended.contains(&record.id), ..record })) }

    pub(crate) fn without(self, claim: Uuid) -> Self { self.map_claims(|record| (record.id != claim).then_some(record)) }

    pub(crate) fn compacted(self, checkpoint: Option<Uuid>, vault: Option<Vault>) -> Self {
        let Self { lineage, status, .. } = self.map_claims(|record| (!record.ended).then_some(record));
        Self { lineage, vault, status: Active { checkpoint, ..status } }
    }

    pub(crate) fn departing(mut self, claim: Uuid) -> Self {
        self.status.departures.push(claim);
        self
    }

    pub(crate) fn arriving(&self, claim: Uuid, vault: Option<Vault>, status: Status) -> Head { Head { lineage: self.relocated(claim), vault, status } }

    pub(crate) fn moved(&self, claim: Uuid, to: String) -> Head { Head { lineage: self.relocated(claim), vault: self.vault.clone(), status: Status::Moved { to } } }

    pub(crate) fn reset(self) -> Self {
        let status = Active { departures: self.status.departures, ..Active::default() };
        Self { lineage: [self.lineage, vec![Uuid::new_v4()]].concat(), vault: None, status }
    }

    pub(crate) fn relocated(&self, claim: Uuid) -> Vec<Uuid> { [self.lineage.as_slice(), &[claim]].concat() }

    fn map_claims(self, change: impl FnMut(ClaimRecord) -> Option<ClaimRecord>) -> Self {
        let claims = self.status.claims.into_iter().filter_map(change).collect();
        Self { status: Active { claims, ..self.status }, ..self }
    }
}
