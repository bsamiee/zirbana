use core::{iter, num::NonZero};

use bytesize::GIB;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::Owner;

use crate::servers::Capacity;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const EXPIRY: &str = "expires-at";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn marks(owner: Uuid, expires_at: Option<Timestamp>) -> impl Iterator<Item = (&'static str, String)> {
    iter::chain([(Owner::KEY, owner.to_string())], expires_at.map(|at| (EXPIRY, at.as_second().to_string())))
}

pub(super) fn expiry(mark: &str) -> Option<Timestamp> { Timestamp::from_second(mark.parse().ok()?).ok() }

pub(super) fn capacity(size: String, has_standby: bool, gibibytes: Option<impl TryInto<u64>>) -> Capacity {
    let storage_bytes = gibibytes.and_then(|gibibytes| NonZero::new(gibibytes.try_into().ok()?.checked_mul(GIB)?));
    Capacity { size, nodes: NonZero::new(1 + u32::from(has_standby)), storage_bytes, .. }
}
