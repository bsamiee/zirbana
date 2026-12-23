use serde::Deserialize;

use super::presentation::{parse_set, presentation};
use super::{RecordKey, RecordSet, Ttl, is_supported};
use crate::changes::{ObservedRecord, RecordChange};
use crate::errors::DnsError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct NativeSet {
    pub key: RecordKey,
    pub ttl: u32,
    pub data: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_native<'text>(key: &RecordKey, ttl: u32, values: impl IntoIterator<Item = &'text str>) -> Result<Option<RecordSet>, DnsError> {
    is_supported(key.kind).then(|| parse_set(key, Ttl::Seconds(ttl), values)).transpose()
}

pub(crate) fn native_sets(changes: &[RecordChange], held: &[ObservedRecord]) -> Result<(Vec<NativeSet>, Vec<NativeSet>), DnsError> {
    let replaced = held.iter().filter(|row| changes.iter().any(|change| *change.key() == row.key)).filter_map(|row| Some((row, row.value.as_ref()?)));
    let deleted = replaced.map(|(row, set)| {
        let data = Vec::<String>::deserialize(&row.native).map_err(DnsError::protocol("read the held record data"))?;
        Ok(NativeSet { key: row.key.clone(), ttl: set.ttl().seconds(&row.key)?, data })
    });
    let created = changes.iter().filter_map(RecordChange::desired).map(|set| {
        let key = set.key();
        Ok(NativeSet { key: key.clone(), ttl: set.ttl().seconds(key)?, data: set.values().iter().map(presentation).collect() })
    });
    Ok((deleted.collect::<Result<_, DnsError>>()?, created.collect::<Result<_, DnsError>>()?))
}
