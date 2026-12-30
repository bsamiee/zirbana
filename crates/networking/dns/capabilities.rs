use std::collections::BTreeSet;

use hickory_resolver::proto::rr::{Name, RecordType};
use itertools::Itertools;

use crate::records::{RecordKey, RecordSet, Ttl};

// --- [VALUES] --------------------------------------------------------------------------

const LONGEST_TTL: u32 = i32::MAX.cast_unsigned();

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REFUSALS]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unsupported {
    #[error("the provider holds no record of this type")]
    Type,
    #[error("its zone does not accept a TTL of {seconds}s. Every zone of the provider accepts {minimum}s to {maximum}s")]
    Ttl { seconds: u32, minimum: u32, maximum: u32 },
    #[error("the provider needs its TTL in seconds")]
    AutomaticTtl,
    #[error("its zone proxies no records. A provider with a proxy offers it once the parent zone delegates to it")]
    Proxy,
    #[error("the provider answers no CNAME at the apex of a zone")]
    ApexCname,
    #[error("the provider holds at most {limit} values in such a set")]
    Values { limit: usize },
    #[error("the provider holds at most {limit} characters there")]
    Characters { limit: usize },
    #[error("the changes at its name are more than one request of the provider takes")]
    Request,
    #[error("the provider protects it from changes until somebody removes that protection")]
    Protected,
    #[error("{0}")]
    Value(&'static str),
}

// --- [CAPABILITIES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub types: &'static [RecordType],
    pub marked_types: &'static [RecordType],
    pub ttl: TtlLimits,
    pub set: SetLimits,
    pub proxies: bool,
    pub flattens_cnames: bool,
    pub separate_records: bool,
}

impl Capabilities {
    pub fn check(&self, apex: &Name, set: &RecordSet) -> Result<(), Unsupported> {
        match set.key() {
            RecordKey { kind, .. } if !self.types.contains(kind) => Err(Unsupported::Type),
            _ if set.is_proxied() && !self.proxies => Err(Unsupported::Proxy),
            RecordKey { name, kind: RecordType::CNAME } if name == apex && !self.flattens_cnames => Err(Unsupported::ApexCname),
            _ if set.is_proxied() => self.set.check(set),
            _ => self.ttl.check(set.ttl()).and_then(|()| self.set.check(set)),
        }
    }

    pub(crate) fn writable(&self, set: &RecordSet) -> RecordSet { if self.ttl.automatic { set.clone() } else { set.with_explicit_ttl() } }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TtlLimits {
    pub minimum: u32,
    pub lowest: u32,
    pub maximum: Option<u32>,
    pub automatic: bool,
}

impl TtlLimits {
    pub fn check(&self, ttl: Ttl) -> Result<(), Unsupported> {
        match ttl {
            Ttl::Automatic => self.automatic.ok_or(Unsupported::AutomaticTtl),
            Ttl::Seconds(seconds) => (self.lowest..=self.longest()).contains(&seconds).ok_or_else(|| self.refused(seconds)),
        }
    }

    pub(crate) fn refused(&self, seconds: u32) -> Unsupported { Unsupported::Ttl { seconds, minimum: self.minimum, maximum: self.longest() } }

    fn longest(&self) -> u32 { self.maximum.unwrap_or(LONGEST_TTL) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SetLimits {
    pub values: Option<usize>,
    pub texts: Option<usize>,
    pub name_servers: Option<usize>,
    pub characters: Option<usize>,
    pub value_characters: Option<usize>,
}

impl SetLimits {
    pub(crate) fn check(&self, set: &RecordSet) -> Result<(), Unsupported> {
        let values = match set.key().kind {
            RecordType::NS => self.name_servers.or(self.values),
            RecordType::TXT => self.texts.or(self.values),
            _ => self.values,
        };
        let sizes = set.zone_values().map(|value| value.chars().count()).collect::<Vec<_>>();
        let exceeded = |limit: Option<usize>, size: usize| limit.filter(|limit| size > *limit);
        let characters = exceeded(self.characters, sizes.iter().sum()).or_else(|| exceeded(self.value_characters, sizes.iter().copied().max().unwrap_or_default()));
        let refusal = exceeded(values, sizes.len()).map(|limit| Unsupported::Values { limit }).or_else(|| characters.map(|limit| Unsupported::Characters { limit }));
        refusal.map_or(Ok(()), Err)
    }
}

// --- [CAPACITY]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capacity {
    pub capabilities: Capabilities,
    pub quota: Quota,
    pub request: RequestLimits,
    pub protected: BTreeSet<RecordKey>,
    pub is_signed: bool,
}

impl Capacity {
    #[must_use]
    pub fn demand(&self, sets: &[RecordSet]) -> usize { if self.capabilities.separate_records { sets.iter().map(|set| set.values().len()).sum() } else { sets.len() } }

    pub(crate) fn refusals<'set>(&self, sets: &'set [RecordSet]) -> impl Iterator<Item = (&'set RecordKey, Unsupported)> {
        let oversized = self.request.oversized(sets.iter().map(|set| (set.key(), RequestSize::addition(set))));
        let protected = sets.iter().map(RecordSet::key).filter(move |key| self.protected.contains(*key));
        oversized.into_iter().map(|key| (key, Unsupported::Request)).chain(protected.map(|key| (key, Unsupported::Protected)))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Quota {
    pub limit: Option<usize>,
    pub used: Option<usize>,
}

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestLimits {
    pub additions: Option<usize>,
    pub deletions: Option<usize>,
    pub values: Option<usize>,
    pub characters: Option<usize>,
}

impl RequestLimits {
    pub(crate) fn admits(&self, size: RequestSize) -> bool {
        let sizes = [(self.additions, size.additions), (self.deletions, size.deletions), (self.values, size.values), (self.characters, size.characters)];
        sizes.into_iter().all(|(limit, size)| limit.is_none_or(|limit| size <= limit))
    }

    pub(crate) fn oversized<'key>(&self, changes: impl IntoIterator<Item = (&'key RecordKey, RequestSize)>) -> BTreeSet<&'key RecordKey> {
        let by_name = changes.into_iter().map(|(key, size)| (&key.name, (key, size))).into_group_map();
        let exceeding = by_name.into_values().filter(|group| !self.admits(group.iter().map(|(_, size)| *size).sum()));
        exceeding.filter_map(|group| group.into_iter().map(|(key, _)| key).min()).collect()
    }
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "google"))]
impl RequestLimits {
    pub(crate) fn batches<T, Rank: Ord>(self, changes: Vec<NativeChange<'_, T>>, rank: impl Fn(&T) -> Rank) -> impl Iterator<Item = Vec<T>> {
        let by_name = changes.into_iter().map(|change| (&change.key.name, change)).into_group_map();
        let ranked = by_name.into_iter().map(|(name, group)| {
            let size = group.iter().map(|change| change.size).sum::<RequestSize>();
            let natives = group.into_iter().map(|change| change.native).collect::<Vec<_>>();
            ((natives.iter().map(&rank).min(), name), (size, natives))
        });
        let groups = ranked.sorted_unstable_by(|(left, _), (right, _)| left.cmp(right)).map(|(_, group)| group);
        let batches = groups.coalesce(move |(taken, mut batch), (size, group)| {
            if self.admits(taken + size) {
                batch.extend(group);
                Ok((taken + size, batch))
            } else {
                Err(((taken, batch), (size, group)))
            }
        });
        batches.map(|(_, batch)| batch)
    }
}

#[derive(Debug, Clone, Copy, Default, derive_more::Add, derive_more::Sum)]
pub(crate) struct RequestSize {
    pub(crate) additions: usize,
    pub(crate) deletions: usize,
    pub(crate) values: usize,
    pub(crate) characters: usize,
}

impl RequestSize {
    fn addition(set: &RecordSet) -> Self { Self { additions: 1, values: set.values().len(), characters: set.zone_values().map(|value| value.chars().count()).sum(), ..Self::default() } }
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "google"))]
pub(crate) struct NativeChange<'plan, T> {
    pub(crate) key: &'plan RecordKey,
    pub(crate) size: RequestSize,
    pub(crate) native: T,
}
