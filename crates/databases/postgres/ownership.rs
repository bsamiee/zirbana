use core::array;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, prelude::BASE64_STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use itertools::Itertools;
use pbkdf2::pbkdf2_hmac_array;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::SerializeDisplay;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, types::Json};
use stringprep::saslprep;

use crate::errors::PostgresError;
use crate::server::{Server, execute, execute_formatted, identifier, literal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OWNERSHIP_COMMENTS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Claim {
    #[default]
    Nobody,
    Own,
    Another,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct OwnershipComment {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) adopted_from: Option<String>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub(crate) settings_pending: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) extensions: BTreeMap<String, ExtensionBuild>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExtensionBuild {
    version: String,
    outdated_files: BTreeSet<u32>,
}

impl OwnershipComment {
    pub(crate) fn new(owner: &str) -> Self { Self { owner: Some(owner.to_owned()), ..Self::default() } }

    // --- [DECODING]

    pub(crate) fn decode(comment: Option<&str>, owner: &str) -> (Claim, Self) {
        let fields = comment.and_then(|comment| comment.parse::<Value>().ok()).filter(Value::is_object);
        let recorded_owner = fields.as_ref().and_then(|fields| fields.get("owner")?.as_str());
        let record = fields.as_ref().and_then(|fields| Self::deserialize(fields).ok());
        match (recorded_owner, record) {
            (None, record) => (Claim::Nobody, record.unwrap_or_default()),
            (Some(recorded_owner), Some(record)) if recorded_owner == owner => (Claim::Own, record),
            (Some(_), _) => (Claim::Another, Self::default()),
        }
    }

    pub(crate) async fn read(connection: &mut PgConnection, database: &str, owner: &str) -> Result<(Claim, Self), sqlx::Error> {
        let comment = sqlx::query_scalar::<_, Option<String>>("SELECT shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname = $1");
        Ok(Self::decode(comment.bind(database).fetch_optional(connection).await?.flatten().as_deref(), owner))
    }

    // --- [ENCODING]

    pub(crate) fn statement(&self, object: &str, name: &str) -> String { format!("COMMENT ON {object} {} IS {}", identifier(name), literal(&serde_json::json!(self).to_string())) }

    pub(crate) async fn write(&self, connection: &mut PgConnection, database: &str) -> Result<(), sqlx::Error> { execute(connection, self.statement("DATABASE", database)).await }
}

// --- [RIGHTS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display, SerializeDisplay)]
#[serde(rename_all = "lowercase")]
pub enum Excess {
    #[display("{_0}")]
    Attribute(Attribute),
    #[display("membership in `{role}`{}", if *is_revocable { String::new() } else { format!(", which `{grantor}` granted and alone can revoke") })]
    Membership { role: String, grantor: String, is_revocable: bool },
}

impl Excess {
    pub(crate) const fn is_revocable(&self) -> bool {
        match self {
            Self::Attribute(_) => true,
            Self::Membership { is_revocable, .. } => *is_revocable,
        }
    }

    pub(crate) fn revocation(&self, holder: &str) -> String {
        let holder = identifier(holder);
        match self {
            Self::Attribute(attribute) => format!("ALTER ROLE {holder} NO{attribute}"),
            Self::Membership { role, grantor, .. } => format!("REVOKE {} FROM {holder} GRANTED BY {} CASCADE", identifier(role), identifier(grantor)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "UPPERCASE")]
#[display(rename_all = "UPPERCASE")]
pub enum Attribute {
    Superuser,
    CreateDb,
    CreateRole,
    Replication,
    BypassRls,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum RoleUse {
    #[display("is a superuser")]
    Superuser,
    #[display("answers to another administrator")]
    Unadministered,
    #[display("owns objects of database `{_0}`")]
    Owner(String),
    #[display("holds rights on database `{_0}`")]
    Grantee(String),
}

// --- [PASSWORDS]

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoredPassword {
    Missing,
    Hidden,
    Scram(Verifier),
}

impl StoredPassword {
    pub(crate) fn secret(&self) -> Option<SecretString> {
        match self {
            Self::Missing | Self::Hidden => None,
            Self::Scram(verifier) => Some(verifier.secret()),
        }
    }

    #[cfg(feature = "docker")]
    pub(crate) fn is_of(&self, role: &str, password: &SecretString) -> bool { matches!(self, Self::Scram(verifier) if *verifier == Verifier::new(role, password)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Verifier(String);

impl Verifier {
    pub(crate) fn new(role: &str, password: &SecretString) -> Self {
        const ITERATIONS: u32 = 4096;
        let (password, salt) = (password.expose_secret(), Sha256::digest(role).into_iter().take(16).collect::<Vec<_>>());
        let normalized = saslprep(password).unwrap_or(Cow::Borrowed(password));
        let salted = pbkdf2_hmac_array::<Sha256, 32>(normalized.as_bytes(), &salt, ITERATIONS);
        let block = array::from_fn::<u8, 64, _>(|index| salted.get(index).copied().unwrap_or_default());
        let [client_key, server_key] = ["Client Key", "Server Key"].map(|name| Hmac::<Sha256>::new(&block.into()).chain_update(name).finalize().into_bytes());
        let encoded = |bytes: &[u8]| BASE64_STANDARD.encode(bytes);
        Self(format!("SCRAM-SHA-256${ITERATIONS}:{}${}:{}", encoded(&salt), encoded(&Sha256::digest(client_key)), encoded(&server_key)))
    }

    pub(crate) fn literal(&self) -> String { literal(&self.0) }

    pub(crate) fn secret(&self) -> SecretString { self.0.clone().into() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub(crate) async fn mark(&self, connection: &mut PgConnection, databases: &[&str], roles: &[&str], change: &Value) -> Result<(), sqlx::Error> {
        const MARKING: &str = "
            WITH objects(object, name, comment) AS (
                SELECT 'DATABASE', datname, shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname::text = ANY($1)
                UNION ALL SELECT 'ROLE', rolname, shobj_description(oid, 'pg_authid') FROM pg_catalog.pg_roles WHERE rolname::text = ANY($2)
            ), marks(object, name, mark) AS (SELECT object, name, CASE WHEN comment IS JSON OBJECT THEN comment::jsonb ELSE '{}' END FROM objects),
            changed(object, name, mark, next) AS (SELECT object, name, mark, jsonb_strip_nulls(mark || $4) FROM marks WHERE coalesce(mark ->> 'owner' = $3, $4 ? 'owner'))
            SELECT string_agg(format('COMMENT ON %s %I IS %L', object, name, next), '; ') FROM changed WHERE next <> mark HAVING count(*) > 0";
        execute_formatted(connection, sqlx::query_scalar(MARKING).bind(databases).bind(roles).bind(self.owner).bind(Json(change))).await
    }
}

pub(crate) fn lock_names<'names>(names: impl IntoIterator<Item = &'names str>) -> String {
    let locks = names.into_iter().sorted_unstable().dedup().map(|name| format!("; SELECT pg_advisory_lock(hashtextextended({}, 0))", literal(name)));
    format!("SET LOCAL lock_timeout = 0{}", locks.format(""))
}

pub(crate) async fn database_owner(connection: &mut PgConnection) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_get_userbyid(datdba)::text FROM pg_catalog.pg_database WHERE datname = current_database()").fetch_one(connection).await
}

pub(crate) fn unowned(kind: &str, name: &str) -> PostgresError { PostgresError::refused(format_args!("{kind} `{name}`"), "exists without this owner's comment") }
