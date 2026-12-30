use serde::Deserialize;
use zirbana_accounts::Observation;

use super::Record;
use crate::capabilities::{NativeChange, RequestLimits, RequestSize, Unsupported};
use crate::errors::DnsError;
use crate::records::{RecordChange, RecordKey, presentation::PresentationFormat};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct NativeSet<'plan> {
    pub(super) key: &'plan RecordKey,
    pub(super) ttl: u32,
    pub(super) texts: Vec<String>,
}

impl NativeSet<'_> {
    pub(super) fn size(&self, additions: usize, deletions: usize) -> RequestSize {
        let texts = self.texts.len();
        let characters = self.texts.iter().map(|text| text.chars().count()).sum::<usize>();
        RequestSize { additions, deletions, values: texts * (additions + deletions), characters: characters * (additions + deletions) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn native_sets<'plan>(changes: &'plan [RecordChange], previous: &'plan [Observation<Record>], form: PresentationFormat) -> Result<(Vec<NativeSet<'plan>>, Vec<NativeSet<'plan>>), DnsError> {
    let deletions = previous.iter().filter_map(|row| Some((row.observed.content.set()?, &row.observed.native)));
    let deletions = deletions.map(|(set, texts)| Ok(NativeSet { key: set.key(), ttl: set.seconds()?, texts: Vec::deserialize(texts).map_err(DnsError::protocol("read the original record data"))? }));
    let additions = changes.iter().filter_map(|change| change.desired.as_ref());
    let additions = additions.map(|set| Ok(NativeSet { key: set.key(), ttl: set.seconds()?, texts: set.values().iter().map(|value| form.write(value)).collect() }));
    Ok((deletions.collect::<Result<_, DnsError>>()?, additions.collect::<Result<_, DnsError>>()?))
}

pub(super) fn check_requests<T>(changes: &[NativeChange<'_, T>], limits: RequestLimits) -> Result<(), DnsError> {
    let oversized = limits.oversized(changes.iter().map(|change| (change.key, change.size))).pop_first();
    oversized.map_or(Ok(()), |key| Err(DnsError::Unsupported { key: key.clone(), reason: Unsupported::Request, source: None }))
}
