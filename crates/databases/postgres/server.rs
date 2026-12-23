use core::num::NonZero;
use std::collections::BTreeMap;

use sqlx::{FromRow, PgConnection};

use crate::connection::Endpoints;
use crate::databases::Database;
use crate::extensions::ExtensionChange;
use crate::roles::Role;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Server<'server> {
    pub endpoints: Endpoints<'server>,
    pub owner: &'server str,
    pub reserved_schemas: &'server [&'server str],
    pub concurrency: NonZero<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub max_connections: u32,
    pub superuser_reserved_connections: u32,
    pub reserved_connections: u32,
    pub open_files: Option<u64>,
}

impl Capacity {
    pub(crate) async fn read(connection: &mut PgConnection, open_files: Option<u64>) -> Result<Self, sqlx::Error> {
        #[derive(FromRow)]
        struct Row {
            maximum: i32,
            superusers: i32,
            reserved: i32,
        }
        let Row { maximum, superusers, reserved } = sqlx::query_as(
            "SELECT current_setting('max_connections')::int AS maximum, current_setting('superuser_reserved_connections')::int AS superusers,
                    current_setting('reserved_connections')::int AS reserved",
        )
        .fetch_one(connection)
        .await?;
        Ok(Self { max_connections: maximum.cast_unsigned(), superuser_reserved_connections: superusers.cast_unsigned(), reserved_connections: reserved.cast_unsigned(), open_files })
    }
}

#[derive(Debug, Clone)]
pub struct LiveState {
    pub free_bytes: Option<u64>,
    pub capacity: Capacity,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub roles: BTreeMap<String, Role>,
    pub databases: BTreeMap<String, Database>,
}
