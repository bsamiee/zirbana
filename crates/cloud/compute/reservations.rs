use core::fmt;

use serde::Serialize;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "google")]
pub(crate) mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reservation {
    pub id: String,
    pub account: String,
    pub zone: String,
    pub available: u32,
    pub observed: jiff::Timestamp,
}

impl fmt::Display for Reservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "reservation {} ({}) has {} available in {} at {}", self.id, self.account, self.available, self.zone, self.observed)
    }
}
