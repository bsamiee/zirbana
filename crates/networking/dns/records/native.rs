use serde::Deserialize;
use zirbana_accounts::{Observation, Provider, ProviderError};

use super::presentation::{parse_value, presentation};
use super::{RecordKey, RecordSet, Ttl};
use crate::changes::{Record, RecordChange};
use crate::errors::DnsError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct NativeSet {
    pub key: RecordKey,
    pub ttl: u32,
    pub data: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_native<'text>(provider: Provider, key: &RecordKey, ttl: Option<impl TryInto<u32>>, values: impl IntoIterator<Item = &'text str>) -> Result<RecordSet, DnsError> {
    let ttl = ttl.and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| ProviderError::incomplete(provider, key))?;
    RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), values.into_iter().map(|value| parse_value(key, value, false)).collect::<Result<Vec<_>, _>>()?)
}

pub(crate) fn native_sets(changes: &[RecordChange], held: &[Observation<Record>]) -> Result<(Vec<NativeSet>, Vec<NativeSet>), DnsError> {
    let replaced = held.iter().map(|row| &row.observed).filter(|row| changes.iter().any(|change| *change.key() == row.key)).filter_map(|row| Some((row, row.value.as_ref()?)));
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
