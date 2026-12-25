use serde::Deserialize;
use zirbana_accounts::{Observation, Provider, ProviderError};

use super::presentation::{TextForm, parse_value, presentation};
use super::{RecordKey, RecordSet, Ttl};
use crate::changes::{Record, RecordChange};
use crate::errors::DnsError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct NativeSet {
    pub key: RecordKey,
    pub ttl: u32,
    pub data: Vec<String>,
}

impl NativeSet {
    fn new(set: &RecordSet, data: Vec<String>) -> Result<Self, DnsError> { Ok(Self { key: set.key().clone(), ttl: set.ttl().seconds(set.key())?, data }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_native<'text>(
    provider: Provider,
    key: &RecordKey,
    ttl: Option<impl TryInto<u32>>,
    values: impl IntoIterator<Item = &'text str>,
    form: TextForm,
) -> Result<RecordSet, DnsError> {
    let ttl = ttl.and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| ProviderError::incomplete(provider, key))?;
    RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), values.into_iter().map(|value| parse_value(key, value, form)).collect::<Result<Vec<_>, _>>()?)
}

pub(crate) fn native_sets(changes: &[RecordChange], held: &[Observation<Record>], form: TextForm) -> Result<(Vec<NativeSet>, Vec<NativeSet>), DnsError> {
    let replaced = held.iter().map(|row| &row.observed).filter(|row| changes.iter().any(|change| *change.key() == row.key));
    let deleted = replaced.filter_map(|row| Some((row.value.as_ref()?, &row.native))).map(|(set, native)| {
        let data = Vec::deserialize(native).map_err(DnsError::protocol("read the held record data"))?;
        NativeSet::new(set, data)
    });
    let created = changes.iter().filter_map(RecordChange::desired).map(|set| NativeSet::new(set, set.values().iter().map(|value| presentation(value, form)).collect()));
    Ok((deleted.collect::<Result<_, _>>()?, created.collect::<Result<_, _>>()?))
}
