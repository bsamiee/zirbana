use core::array;
use std::borrow::Cow;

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

use crate::server::{Server, execute_formatted, identifier, literal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMENTS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Claim {
    #[default]
    Nobody,
    Own,
    Another,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OwnershipComment {
    pub(crate) owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) adopted_from: Option<String> = None,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub(crate) settings_pending: bool = false,
}

impl OwnershipComment {
    pub(crate) fn new(owner: &str) -> Self { Self { owner: owner.to_owned(), .. } }

    #[cfg(feature = "docker")]
    pub(crate) fn read(comment: Option<&str>, owner: &str) -> Option<Self> { Self::deserialize(comment?.parse::<Value>().ok()?).ok().filter(|mark| mark.owner == owner) }

    pub(crate) fn statement(&self, object: &str, name: &str) -> String { format!("COMMENT ON {object} {} IS {}", identifier(name), literal(&serde_json::json!(self).to_string())) }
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
            SELECT string_agg(format('COMMENT ON %s %I IS %L', object, name, next), '; ') FROM (
                SELECT 'DATABASE', datname, shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname::text = ANY($1)
                UNION ALL SELECT 'ROLE', rolname, shobj_description(oid, 'pg_authid') FROM pg_catalog.pg_roles WHERE rolname::text = ANY($2)
            ) objects(object, name, comment) CROSS JOIN LATERAL (SELECT CASE WHEN comment IS JSON OBJECT THEN comment::jsonb ELSE '{}' END) m(mark)
            CROSS JOIN LATERAL jsonb_strip_nulls(mark || $4) next WHERE coalesce(mark ->> 'owner' = $3, $4 ? 'owner') AND next <> mark HAVING count(*) > 0";
        execute_formatted(connection, sqlx::query_scalar(MARKING).bind(databases).bind(roles).bind(self.owner).bind(Json(change))).await
    }
}

pub(crate) fn lock_names<'names>(names: impl IntoIterator<Item = &'names str>) -> String {
    let locks = names.into_iter().sorted_unstable().dedup().map(|name| format!("; SELECT pg_advisory_lock(hashtextextended({}, 0))", literal(name)));
    format!("SET LOCAL lock_timeout = 0{}", locks.format(""))
}
