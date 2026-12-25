use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use hmac_sha256::{HMAC, Hash};
use pbkdf2::pbkdf2_hmac_array;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use stringprep::saslprep;

use crate::connection::{execute, identifier, literal};
use crate::databases::{Acquisition, Claim, SchemaState};
use crate::errors::PostgresError;
use crate::extensions;
use crate::installation::RoleNames;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MARKS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub(crate) owner: String,
    pub(crate) schema: Option<SchemaState>,
    pub(crate) schema_basis: Option<String>,
    #[serde(default)]
    pub(crate) settings_pending: bool,
}

impl Mark {
    pub(crate) fn decode(comment: Option<&str>, owner: &str) -> (Claim, Option<Self>) {
        let held = comment.and_then(|comment| comment.parse::<serde_json::Value>().ok());
        match held.as_ref().and_then(|held| held.get("owner")?.as_str()) {
            Some(marked) if marked == owner => (Claim::Own, held.as_ref().and_then(|held| Self::deserialize(held).ok())),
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
    pub(crate) needs_password: bool,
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
        BASE64_STANDARD.decode(&self.salt).is_ok_and(|salt| {
            let [_, server_key] = keys(password, &salt, self.rounds);
            server_key == self.server_key
        })
    }
}

pub(crate) fn verifier(password: &SecretString) -> String {
    const ROUNDS: u32 = 4096;
    let salt = UnwrapErr(SysRng).random::<[u8; 16]>();
    let [stored_key, server_key] = keys(password, &salt, ROUNDS);
    format!("SCRAM-SHA-256${ROUNDS}:{}${stored_key}:{server_key}", BASE64_STANDARD.encode(salt))
}

fn keys(password: &SecretString, salt: &[u8], rounds: u32) -> [String; 2] {
    let stated = password.expose_secret();
    let prepared = saslprep(stated).unwrap_or(Cow::Borrowed(stated));
    let salted = pbkdf2_hmac_array::<Sha256, 32>(prepared.as_bytes(), salt, rounds);
    [Hash::hash(&HMAC::mac("Client Key", salted)), HMAC::mac("Server Key", salted)].map(|key| BASE64_STANDARD.encode(key))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Cluster {
    pub(crate) async fn read(connection: &mut PgConnection, shows_verifiers: bool, (databases, roles): (&[&str], &[&str])) -> Result<Self, sqlx::Error> {
        let accounts = if shows_verifiers { "pg_authid" } else { "pg_roles" };
        let query = format!("WITH accounts AS (SELECT * FROM pg_catalog.{accounts}) {}", include_str!("ownership.sql"));
        sqlx::query_as(AssertSqlSafe(query)).bind(databases).bind(roles).bind(extensions::PATHS).fetch_one(connection).await
    }

    pub(crate) fn withholds_role(&self, role: &str, owner: &str, adopted: &BTreeSet<&str>) -> bool {
        let claim = self.roles.get(role).map(|held| held.claim(owner));
        claim == Some(Claim::Another) || claim == Some(Claim::Nobody) && !adopted.contains(role)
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
