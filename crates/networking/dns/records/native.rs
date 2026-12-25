use core::convert::identity;

use itertools::{Either, Itertools};
use serde::Deserialize;
use zirbana_accounts::{Observation, Provider, ProviderError};

use super::presentation::TextForm;
use super::{RecordKey, RecordSet, Ttl};
use crate::changes::{Record, RecordChange, batched};
use crate::errors::DnsError;

// --- [VALUES] --------------------------------------------------------------------------

const BATCH_VALUES: usize = 1_000;
const BATCH_CHARACTERS: usize = 32_000;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct NativeSet {
    pub key: RecordKey,
    pub ttl: u32,
    pub data: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn parse_native(provider: Provider, key: &RecordKey, ttl: Option<impl TryInto<u32>>, values: &[impl AsRef<str>], form: TextForm) -> Result<RecordSet, DnsError> {
    let ttl = ttl.and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| ProviderError::incomplete(provider, key))?;
    RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), values.iter().map(|value| form.parse(key, value.as_ref())).collect::<Result<Vec<_>, _>>()?)
}

pub(crate) fn native_batches(changes: &[RecordChange], held: &[Observation<Record>], form: TextForm) -> Result<impl Iterator<Item = (Vec<NativeSet>, Vec<NativeSet>)>, DnsError> {
    let native = |set: &RecordSet, data| Ok::<_, DnsError>(NativeSet { key: set.key().clone(), ttl: set.ttl().seconds(set.key())?, data });
    let replaced = held.iter().filter_map(|row| Some((row.observed.value.as_ref()?, &row.observed.native)));
    let deleted = replaced.map(|(set, data)| native(set, Vec::deserialize(data).map_err(DnsError::protocol("read the held record data"))?).map(Either::Left));
    let created = changes.iter().filter_map(|change| change.desired.as_ref()).map(|set| native(set, set.values().iter().map(|value| form.write(value)).collect()).map(Either::Right));
    let rows = deleted.chain(created).map_ok(|row| (row.as_ref().into_inner().key.name.clone(), row)).collect::<Result<Vec<_>, _>>()?;
    let fits = |batch: &[Either<NativeSet, NativeSet>], group: &[Either<NativeSet, NativeSet>]| {
        let values = || batch.iter().chain(group).flat_map(|row| &row.as_ref().into_inner().data);
        values().count() <= BATCH_VALUES && values().map(|value| value.chars().count()).sum::<usize>() <= BATCH_CHARACTERS
    };
    Ok(batched(rows, fits).map(|batch| batch.into_iter().partition_map(identity)))
}
