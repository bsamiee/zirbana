use std::collections::{BTreeMap, BTreeSet};

use hmac_sha256::HMAC;
use pbkdf2::pbkdf2_hmac_array;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::{AssertSqlSafe, FromRow, PgConnection};

use crate::connection::{execute, identifier, literal};
use crate::databases::{Acquisition, Claim, SchemaState};
use crate::errors::PostgresError;
use crate::extensions;
use crate::roles::RoleNames;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MARKS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub(crate) owner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) schema: Option<SchemaState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) schema_basis: Option<String>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub(crate) settings_pending: bool,
}

impl Mark {
    pub(crate) fn decode(comment: Option<&str>, owner: &str) -> (Claim, Option<Self>) {
        match comment.and_then(|comment| PostgresError::decode::<Self>("comment", comment.as_bytes()).ok()) {
            Some(mark) if mark.owner == owner => (Claim::Own, Some(mark)),
            Some(_) => (Claim::Another, None),
            None => (Claim::Nobody, None),
        }
    }

    pub(crate) async fn update(connection: &mut PgConnection, (database, owner): (&str, &str), change: impl FnOnce(Self) -> Self) -> Result<(), PostgresError> {
        let comment = sqlx::query_scalar::<_, Option<String>>("SELECT shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname = $1");
        let (claim, held) = Self::decode(comment.bind(database).fetch_optional(&mut *connection).await?.flatten().as_deref(), owner);
        (claim != Claim::Another).ok_or_else(|| unowned("database", database))?;
        let changed = change(held.clone().unwrap_or_else(|| Self { owner: owner.to_owned(), schema: None, schema_basis: None, settings_pending: false }));
        if held.as_ref() != Some(&changed) {
            let written = serde_json::to_string(&changed).map_err(|source| sqlx::Error::Encode(source.into()))?;
            execute(connection, format!("COMMENT ON DATABASE {} IS {}", identifier(database), literal(&written))).await?;
        }
        Ok(())
    }
}

// --- [HOLDERS]

#[derive(Debug, FromRow)]
pub(crate) struct Cluster {
    pub(crate) max_connections: i32,
    pub(crate) reserved_connections: i32,
    #[sqlx(json)]
    pub(crate) library_paths: BTreeMap<String, String>,
    #[sqlx(json)]
    pub(crate) databases: BTreeMap<String, HeldDatabase>,
    #[sqlx(json)]
    pub(crate) roles: BTreeMap<String, HeldRole>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct HeldDatabase {
    pub(crate) owner: String,
    comment: Option<String>,
}

impl HeldDatabase {
    pub(crate) fn mark(&self, owner: &str) -> (Claim, Option<Mark>) { Mark::decode(self.comment.as_deref(), owner) }
}

#[derive(Debug, Deserialize)]
pub(crate) struct HeldRole {
    comment: Option<String>,
    pub(crate) is_enabled: bool,
    pub(crate) is_widened: bool,
    pub(crate) is_expiring: bool,
    pub(crate) is_connected: bool,
    pub(crate) connection_limit: Option<i32>,
    pub(crate) verifier: Option<Verifier>,
}

impl HeldRole {
    pub(crate) fn claim(&self, owner: &str) -> Claim { Mark::decode(self.comment.as_deref(), owner).0 }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Verifier {
    rounds: u32,
    salt: String,
    server_key: String,
}

impl Verifier {
    pub(crate) fn accepts(&self, password: &SecretString) -> bool {
        hex::decode(&self.salt).is_ok_and(|salt| {
            let salted = pbkdf2_hmac_array::<Sha256, 32>(password.expose_secret().as_bytes(), &salt, self.rounds);
            hex::encode(HMAC::mac("Server Key", salted)) == self.server_key
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Cluster {
    pub(crate) async fn read(connection: &mut PgConnection, shows_verifiers: bool, (databases, roles): (&[&str], &[&str])) -> Result<Self, sqlx::Error> {
        let accounts = if shows_verifiers { "pg_authid" } else { "pg_roles" };
        let query = format!("WITH accounts AS (SELECT * FROM pg_catalog.{accounts}), {} {}", include_str!("roles/restrictions.sql"), include_str!("ownership.sql"));
        sqlx::query_as(AssertSqlSafe(query)).bind(databases).bind(roles).bind(extensions::PATHS).fetch_one(connection).await
    }

    pub(crate) fn withholds_role(&self, role: &str, owner: &str, adopted: &BTreeSet<&str>) -> bool {
        self.roles.get(role).is_some_and(|held| match held.claim(owner) {
            Claim::Own => false,
            Claim::Nobody => !adopted.contains(role),
            Claim::Another => true,
        })
    }

    pub(crate) fn withholds_database(&self, (name, roles): (&str, &RoleNames), owner: &str, acquisition: Acquisition) -> bool {
        self.databases.get(name).is_some_and(|held| match (held.mark(owner).0, acquisition) {
            (Claim::Own, _) | (_, Acquisition::Read) | (Claim::Nobody, Acquisition::Adopt) => false,
            (Claim::Another, Acquisition::Create | Acquisition::Adopt) => true,
            (Claim::Nobody, Acquisition::Create) => !(self.is_own(&held.owner, owner) && roles.iter().any(|role| role == held.owner)),
        })
    }

    pub(crate) fn is_own(&self, role: &str, owner: &str) -> bool { self.roles.get(role).is_some_and(|held| held.claim(owner) == Claim::Own) }
}

pub(crate) fn role_mark(owner: &str) -> String { serde_json::json!({ "owner": owner }).to_string() }

pub(crate) fn unowned(kind: &str, name: &str) -> PostgresError { PostgresError::refused(format_args!("{kind} `{name}`"), "exists without this owner's mark") }
