use std::collections::BTreeSet;

use hickory_resolver::proto::rr::RecordType;

use crate::changes::{RecordChange, RecordPlan, combine};
use crate::errors::DnsError;
use crate::records::RecordSet;
use crate::zones::ZoneClient;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Present,
    Resume,
    CleanUp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn present_challenge(&self, owner: &str, proof: &RecordSet, resumed: bool) -> Result<RecordPlan, DnsError> {
        self.challenge(owner, proof, if resumed { Step::Resume } else { Step::Present }).await
    }

    pub async fn clean_up_challenge(&self, owner: &str, proof: &RecordSet) -> Result<RecordPlan, DnsError> { self.challenge(owner, proof, Step::CleanUp).await }

    async fn challenge(&self, owner: &str, proof: &RecordSet, step: Step) -> Result<RecordPlan, DnsError> {
        let capabilities = self.records.capabilities();
        let key = proof.key();
        self.zone().apex()?.zone_of(&key.name).ok_or_else(|| DnsError::OutsideZone(key.clone()))?;
        (key.kind == RecordType::TXT && capabilities.accepts(proof.ttl())).ok_or_else(|| DnsError::Unsupported(key.clone()))?;
        let keys = BTreeSet::from([key.clone()]);
        let expected = self.records.observe(&keys).await?;
        let rows = expected.iter().filter(|record| &record.key == key);
        let before = combine(rows.clone().map(|row| row.value.as_ref())).map_err(|()| DnsError::Conflict(key.clone()))?;
        let foreign = rows.filter(|row| row.value.as_ref().is_some_and(|set| !set.values().is_disjoint(proof.values()))).any(|row| row.owner.as_deref() != Some(owner));
        let conflicting = expected.iter().any(|row| row.key.kind == RecordType::CNAME) || foreign && (step == Step::Present || capabilities.marks_records);
        (!conflicting).ok_or_else(|| DnsError::Conflict(key.clone()))?;
        let values = before.as_ref().map(RecordSet::values);
        let next = match step {
            Step::Present | Step::Resume => Some(values.map_or_else(|| proof.values().clone(), |values| values | proof.values())),
            Step::CleanUp => values.map(|values| values - proof.values()),
        }
        .filter(|values| !values.is_empty());
        let after = next.map(|remaining| before.as_ref().unwrap_or(proof).with_values(remaining));
        let changes = RecordChange::between(before, after.as_ref()).into_iter().collect();
        Ok(RecordPlan { zone: self.zone().clone(), concurrency: capabilities.concurrency, owner: owner.to_owned(), keys, expected, changes })
    }
}
