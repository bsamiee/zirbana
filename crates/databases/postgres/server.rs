use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use crate::connection::Endpoints;
use crate::databases::Database;
use crate::extensions::ExtensionChange;
use crate::pgbouncer::{DRAIN, PoolerLimits};
use crate::roles::Role;

// --- [VALUES] --------------------------------------------------------------------------

pub const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Server<'server> {
    pub endpoints: Endpoints<'server>,
    pub owner: &'server str,
    pub reserved_schemas: &'server [&'server str] = &[],
    pub system: Option<u64> = None,
    pub concurrency: NonZero<usize>,
    pub drain: Duration = DRAIN,
}

#[derive(Debug, Clone, Default)]
pub struct LiveState {
    pub administrator: Option<String>,
    pub max_connections: u32,
    pub reserved_connections: u32,
    pub open_files: Option<u64>,
    pub free_bytes: Option<u64>,
    pub library_paths: BTreeMap<String, String>,
    pub pooler: Option<PoolerLimits>,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub roles: BTreeMap<String, Role>,
    pub databases: BTreeMap<String, Database>,
}
