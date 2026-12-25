use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Replica {
    pub(crate) roles: BTreeMap<String, Role>,
    pub(crate) create: String,
    pub(crate) comment: Option<String>,
    pub(crate) schemas: Vec<u32>,
    pub(crate) prepare: Vec<String>,
    access: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Role {
    pub(crate) comment: Option<String>,
    create: String,
    finish: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Replica {
    pub(crate) async fn read(connection: &mut PgConnection) -> Result<Self, PostgresError> { Ok(sqlx::query_scalar::<_, Json<Self>>(include_str!("replica.sql")).fetch_one(connection).await?.0) }

    pub(crate) fn create_roles(&self, held: &BTreeSet<String>) -> String {
        let missing = self.roles.iter().filter(|(name, _)| !held.contains(*name)).map(|(_, role)| role);
        missing.clone().map(|role| &role.create).chain(missing.flat_map(|role| &role.finish)).format_with("", |statement, out| out(&format_args!("{statement};\n"))).to_string()
    }

    pub(crate) fn preparation(&self) -> String { self.prepare.iter().chain(&self.access).join(";\n") }
}
