use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Replica {
    pub(crate) roles: BTreeMap<String, Role>,
    pub(crate) create: String,
    pub(crate) schemas: Vec<u32>,
    pub(crate) prepare: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Role {
    pub(crate) comment: Option<String>,
    pub(crate) create: String,
    pub(crate) finish: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Replica {
    pub(crate) async fn read(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let Json(replica) = sqlx::query_scalar(include_str!("replica.sql")).fetch_one(connection).await?;
        Ok(replica)
    }
}
