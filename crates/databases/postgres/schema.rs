use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use self::hazards::{HazardKind, SchemaPlan};

// --- [MODULES] -------------------------------------------------------------------------

pub mod comparison;
pub mod definition;
pub mod dependencies;
pub mod hazards;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    Deferred { files: Vec<(PathBuf, Vec<u8>)>, allowed_hazards: BTreeSet<HazardKind> },
    Planned(Changes),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub schemas: Vec<SchemaPlan>,
    pub options: Vec<String>,
    pub(crate) desired_options: BTreeMap<String, (String, Option<String>)>,
}

impl Changes {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.schemas.is_empty() && self.options.is_empty() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn milliseconds(duration: Duration) -> u128 { duration.as_nanos().div_ceil(Duration::from_millis(1).as_nanos()) }

#[cfg(not(feature = "docker"))]
impl crate::Server<'_> {
    pub(crate) async fn schema_changes(&self, (database, _): (&str, &str), _: &[(PathBuf, Vec<u8>)], _: &BTreeSet<HazardKind>) -> Result<Changes, crate::PostgresError> { Err(unplanned(database)) }

    pub(crate) async fn apply_schema<'credentials>(
        &self,
        change: &crate::DatabaseChange,
        _: &(dyn Fn(&str) -> Option<&'credentials secrecy::SecretString> + Sync),
    ) -> Result<(), crate::PostgresError> {
        match change {
            crate::DatabaseChange::ApplySchema { database, .. } => Err(unplanned(database)),
            _ => Ok(()),
        }
    }
}

#[cfg(not(feature = "docker"))]
fn unplanned(database: &str) -> crate::PostgresError { crate::PostgresError::refused(format_args!("database `{database}`"), "declares a schema, which needs the `docker` feature") }
