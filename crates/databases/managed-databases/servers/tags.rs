use core::iter;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::Owner;

use super::encoding::EXPIRY;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn marks(owner: Uuid, expires_at: Option<Timestamp>) -> impl Iterator<Item = (&'static str, String)> {
    iter::chain([(Owner::KEY, owner.to_string())], expires_at.map(|at| (EXPIRY, at.as_second().to_string())))
}
