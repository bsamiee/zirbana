use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, prelude::BASE64_STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use itertools::Itertools;
use pbkdf2::pbkdf2_hmac_array;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use stringprep::saslprep;

use crate::databases::{Acquisition, Claim, SchemaState};
use crate::server::{execute, identifier, literal};
use crate::{errors::PostgresError, extensions, installation::RoleNames};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OWNERSHIP_COMMENTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct OwnershipComment {
    pub(crate) owner: Option<String>,
    pub(crate) schema: Option<SchemaState>,
    pub(crate) schema_basis: Option<String>,
    pub(crate) schema_catalog: Option<String>,
    pub(crate) settings_pending: bool,
    pub(crate) extensions: BTreeMap<String, ExtensionBuild>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExtensionBuild {
    version: String,
    outdated_files: BTreeSet<u32>,
}

impl OwnershipComment {
    pub(crate) fn decode(comment: Option<&str>, owner: &str) -> (Claim, Option<Self>) {
        let held = comment.and_then(|comment| comment.parse::<serde_json::Value>().ok());
        let marked = held.as_ref().filter(|held| held.get("owner").is_some_and(serde_json::Value::is_string));
        match marked.map(Self::deserialize) {
            Some(Ok(mark)) if mark.owner.as_deref() == Some(owner) => (Claim::Own, Some(mark)),
            Some(_) => (Claim::Another, None),
            None => (Claim::Nobody, held.as_ref().filter(|held| held.is_object()).and_then(|held| Self::deserialize(held).ok())),
        }
    }

    pub(crate) async fn read(connection: &mut PgConnection, (database, owner): (&str, &str)) -> Result<(Claim, Option<Self>), sqlx::Error> {
        let comment = sqlx::query_scalar::<_, Option<String>>("SELECT shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname = $1");
        Ok(Self::decode(comment.bind(database).fetch_optional(connection).await?.flatten().as_deref(), owner))
    }

    pub(crate) async fn write(&self, connection: &mut PgConnection, database: &str) -> Result<(), sqlx::Error> {
        let written = serde_json::to_string(self).map_err(|source| sqlx::Error::Encode(source.into()))?;
        execute(connection, format!("COMMENT ON DATABASE {} IS {}", identifier(database), literal(&written))).await
    }

    pub(crate) async fn update(connection: &mut PgConnection, (database, owner): (&str, &str), change: impl FnOnce(Self) -> Self) -> Result<(), PostgresError> {
        let (claim, held) = Self::read(&mut *connection, (database, owner)).await?;
        (claim != Claim::Another).ok_or_else(|| unowned("database", database))?;
        let changed = Self { owner: Some(owner.to_owned()), ..change(held.clone().unwrap_or_default()) };
        if held.as_ref() != Some(&changed) {
            changed.write(connection, database).await?;
        }
        Ok(())
    }
}

// --- [CATALOG_ENTRIES]

#[derive(Debug, FromRow)]
pub(crate) struct ClusterCatalog {
    pub(crate) major: i32,
    pub(crate) max_connections: i32,
    pub(crate) reserved_connections: i32,
    #[sqlx(json)]
    pub(crate) library_paths: BTreeMap<String, String>,
    #[sqlx(json)]
    pub(crate) databases: BTreeMap<String, DatabaseEntry>,
    #[sqlx(json)]
    pub(crate) roles: BTreeMap<String, RoleEntry>,
}

impl ClusterCatalog {
    pub(crate) async fn read(connection: &mut PgConnection, shows_verifiers: bool, (databases, roles): (&[&str], &[&str])) -> Result<Self, sqlx::Error> {
        let accounts = if shows_verifiers { "pg_authid" } else { "pg_roles" };
        let query = format!("WITH accounts AS (SELECT * FROM pg_catalog.{accounts}) {}", include_str!("ownership.sql"));
        sqlx::query_as(AssertSqlSafe(query)).bind(databases).bind(roles).bind(extensions::PATHS).fetch_one(connection).await
    }

    pub(crate) fn withholds_database(&self, (name, roles): (&str, &RoleNames), owner: &str, acquisition: Acquisition) -> bool {
        self.databases.get(name).is_some_and(|held| match (held.ownership_comment(owner).0, acquisition) {
            (Claim::Own, _) | (_, Acquisition::Read | Acquisition::Retain { .. }) | (Claim::Nobody, Acquisition::Adopt) => false,
            (Claim::Another, Acquisition::Create | Acquisition::Adopt) => true,
            (Claim::Nobody, Acquisition::Create) => !(self.owns_role(&held.owner, owner) && roles.iter().any(|role| role == held.owner)),
        })
    }

    pub(crate) fn owns_role(&self, role: &str, owner: &str) -> bool { self.roles.get(role).is_some_and(|held| held.claim(owner) == Claim::Own) }
}

#[derive(Debug, Deserialize)]
pub(crate) struct DatabaseEntry {
    pub(crate) owner: String,
    comment: Option<String>,
}

impl DatabaseEntry {
    pub(crate) fn ownership_comment(&self, owner: &str) -> (Claim, Option<OwnershipComment>) { OwnershipComment::decode(self.comment.as_deref(), owner) }
}

#[derive(Debug, Deserialize)]
pub(crate) struct RoleEntry {
    comment: Option<String>,
    pub(crate) is_enabled: bool,
    pub(crate) needs_password: bool,
    pub(crate) is_connected: bool,
    pub(crate) connection_limit: Option<i32>,
    restrictions: Vec<(Option<String>, String)>,
    pub(crate) entered: Vec<String>,
    pub(crate) verifier: Option<Verifier>,
}

impl RoleEntry {
    pub(crate) fn claim(&self, owner: &str) -> Claim { OwnershipComment::decode(self.comment.as_deref(), owner).0 }

    pub(crate) fn inherits(&self, principal: &str) -> bool { self.restrictions.iter().any(|(member, _)| member.as_deref() == Some(principal)) }

    pub(crate) fn restrictions<'role>(&'role self, principal: Option<&'role str>) -> impl Iterator<Item = &'role str> {
        self.restrictions.iter().filter(move |(member, _)| principal.is_none() || member.as_deref() != principal).map(|(_, statement)| statement.as_str())
    }

    pub(crate) fn settings_pending(&self, owner: &str) -> bool { OwnershipComment::decode(self.comment.as_deref(), owner).1.is_some_and(|mark| mark.settings_pending) }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Verifier {
    rounds: u32,
    salt: String,
    server_key: String,
}

impl Verifier {
    pub(crate) fn accepts(&self, password: &SecretString) -> bool {
        let stated = password.expose_secret();
        let prepared = saslprep(stated).unwrap_or(Cow::Borrowed(stated));
        let [salt, server_key] = [&self.salt, &self.server_key].map(|held| BASE64_STANDARD.decode(held).ok());
        salt.zip(server_key).is_some_and(|(salt, server_key)| {
            let salted = pbkdf2_hmac_array::<Sha256, 32>(prepared.as_bytes(), &salt, self.rounds);
            Hmac::<Sha256>::new_from_slice(&salted).is_ok_and(|keyed| keyed.chain_update("Server Key").verify_slice(&server_key).is_ok())
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn lock_names<'names>(names: impl IntoIterator<Item = &'names str>) -> String {
    let locks = names.into_iter().sorted_unstable().dedup().map(|name| format!("; SELECT pg_advisory_lock(hashtextextended({}, 0))", literal(name)));
    format!("SET LOCAL lock_timeout = 0{}", locks.format(""))
}

pub(crate) fn role_comment(owner: &str) -> String { serde_json::json!({ "owner": owner }).to_string() }

pub(crate) fn unowned(kind: &str, name: &str) -> PostgresError { PostgresError::refused(format_args!("{kind} `{name}`"), "exists without this owner's comment") }
