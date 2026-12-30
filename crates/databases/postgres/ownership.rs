use core::array;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, prelude::BASE64_STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use pbkdf2::pbkdf2_hmac_array;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use stringprep::saslprep;

use crate::server::{Server, execute, identifier, literal};
use crate::{errors::PostgresError, extensions};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OWNERSHIP_COMMENTS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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

    pub(crate) async fn read_claimable(connection: &mut PgConnection, database: &str, owner: &str) -> Result<Self, PostgresError> {
        match Self::read(connection, database, owner).await? {
            (Claim::Nobody | Claim::Own, record) => Ok(record),
            (Claim::Another, _) => Err(unowned("database", database)),
        }
    }

    // --- [ENCODING]

    pub(crate) fn statement(&self, object: &str, name: &str) -> String { format!("COMMENT ON {object} {} IS {}", identifier(name), literal(&serde_json::json!(self).to_string())) }

    pub(crate) async fn write(&self, connection: &mut PgConnection, database: &str) -> Result<(), sqlx::Error> { execute(connection, self.statement("DATABASE", database)).await }

    pub(crate) async fn update(connection: &mut PgConnection, database: &str, owner: &str, change: impl FnOnce(Self) -> Self) -> Result<(), PostgresError> {
        let record = Self::read_claimable(&mut *connection, database, owner).await?;
        let changed = Self { owner: Some(owner.to_owned()), ..change(record.clone()) };
        if changed != record {
            changed.write(connection, database).await?;
        }
        Ok(())
    }
}

// --- [CATALOG]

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
    pub(crate) fn owns_role(&self, role: &str, owner: &str) -> bool { self.roles.get(role).is_some_and(|entry| entry.claim(owner) == Claim::Own) }

    pub(crate) fn renewals(&self, owner: &str) -> impl Iterator<Item = String> {
        let databases = self.databases.iter().map(move |(name, entry)| ("DATABASE", name, entry.ownership_comment(owner)));
        let roles = self.roles.iter().map(move |(name, entry)| ("ROLE", name, entry.ownership_comment(owner)));
        let pending = databases.chain(roles).filter(|(.., (claim, comment))| *claim == Claim::Own && comment.settings_pending);
        pending.map(|(object, name, (_, comment))| OwnershipComment { settings_pending: false, ..comment }.statement(object, name))
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct DatabaseEntry {
    pub(crate) owner: String,
    comment: Option<String>,
}

impl DatabaseEntry {
    pub(crate) fn ownership_comment(&self, owner: &str) -> (Claim, OwnershipComment) { OwnershipComment::decode(self.comment.as_deref(), owner) }

    pub(crate) fn claim(&self, owner: &str) -> Claim { self.ownership_comment(owner).0 }
}

#[derive(Debug, Deserialize)]
pub(crate) struct RoleEntry {
    comment: Option<String>,
    pub(crate) can_login: bool,
    pub(crate) has_sessions: bool,
    pub(crate) password: StoredPassword,
    pub(crate) connection_limit: Option<i32>,
    attributes: Vec<Attribute>,
    memberships: Vec<Membership>,
    pub(crate) databases: Vec<String>,
    owned_databases: Vec<String>,
    settings: BTreeSet<[String; 3]>,
    is_administered: bool,
}

impl RoleEntry {
    const QUERY: &str = include_str!("ownership/roles.sql");

    pub(crate) fn others(accounts: &str) -> String {
        format!("WITH accounts AS (SELECT * FROM pg_catalog.{accounts} WHERE NOT starts_with(rolname, 'pg_') AND rolname <> current_user) {}", Self::QUERY)
    }

    pub(crate) fn ending(roles: &BTreeMap<String, Self>, valid: &BTreeSet<&str>, owner: &str) -> BTreeSet<String> {
        let ending = roles.iter().filter(|(role, entry)| (entry.can_login || entry.has_sessions) && entry.claim(owner) == Claim::Own && !valid.contains(role.as_str()));
        ending.map(|(role, _)| role.clone()).collect()
    }

    pub(crate) fn ownership_comment(&self, owner: &str) -> (Claim, OwnershipComment) { OwnershipComment::decode(self.comment.as_deref(), owner) }

    pub(crate) fn claim(&self, owner: &str) -> Claim { self.ownership_comment(owner).0 }

    pub(crate) fn has_principal(&self, principal: Principal<'_>) -> bool { self.memberships.iter().any(|membership| membership.is_of(principal)) }

    pub(crate) fn excess(&self, principal: Option<Principal<'_>>) -> Vec<Excess> {
        let memberships = self.memberships.iter().filter(|membership| !principal.is_some_and(|principal| membership.is_of(principal)));
        let memberships = memberships.map(|Membership { role, grantor, is_revocable, .. }| Excess::Membership { role: role.clone(), grantor: grantor.clone(), is_revocable: *is_revocable });
        self.attributes.iter().copied().map(Excess::Attribute).chain(memberships).collect()
    }

    pub(crate) fn uses_beyond(&self, databases: &BTreeSet<&str>) -> Option<NEVec<RoleUse>> {
        let others = |held: &[String], usage: fn(String) -> RoleUse| held.iter().filter(|database| !databases.contains(database.as_str())).cloned().map(usage).collect::<Vec<_>>();
        let superuser = self.attributes.contains(&Attribute::Superuser).then_some(RoleUse::Superuser);
        let foreign = (!self.is_administered).then_some(RoleUse::Unadministered);
        NEVec::try_from_vec(chain!(superuser, foreign, others(&self.owned_databases, RoleUse::Owner), others(&self.databases, RoleUse::Grantee)).collect())
    }

    pub(crate) fn has_settings_of(&self, principal: Principal<'_>, source: &Self) -> bool {
        const ROLE: &str = "role";
        let assumed = match principal {
            Principal::Assumed(role) => Some([String::new(), ROLE.to_owned(), role.to_owned()]),
            Principal::Inherited(_) => None,
        };
        let expected = source.settings.iter().filter(|[_, name, _]| name != ROLE).chain(&assumed).collect::<BTreeSet<_>>();
        self.settings.iter().eq(expected)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Principal<'spec> {
    Assumed(&'spec str),
    Inherited(&'spec str),
}

impl<'spec> Principal<'spec> {
    pub(crate) const fn role(self) -> &'spec str {
        match self {
            Self::Assumed(role) | Self::Inherited(role) => role,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Membership {
    role: String,
    grantor: String,
    options: BTreeSet<MembershipOption>,
    is_revocable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MembershipOption {
    Admin,
    Inherit,
    Set,
}

impl Membership {
    fn is_of(&self, principal: Principal<'_>) -> bool {
        let options: &[_] = match principal {
            Principal::Assumed(_) => &[MembershipOption::Inherit, MembershipOption::Set],
            Principal::Inherited(_) => &[MembershipOption::Inherit],
        };
        self.role == principal.role() && self.options.iter().eq(options)
    }
}

// --- [RIGHTS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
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
        Self::derived(password, ITERATIONS, &Sha256::digest(role).into_iter().take(16).collect::<Vec<_>>())
    }

    fn derived(password: &SecretString, iterations: u32, salt: &[u8]) -> Self {
        let password = password.expose_secret();
        let normalized = saslprep(password).unwrap_or(Cow::Borrowed(password));
        let salted = pbkdf2_hmac_array::<Sha256, 32>(normalized.as_bytes(), salt, iterations);
        let block = array::from_fn::<u8, 64, _>(|index| salted.get(index).copied().unwrap_or_default());
        let [client_key, server_key] = ["Client Key", "Server Key"].map(|name| Hmac::<Sha256>::new(&block.into()).chain_update(name).finalize().into_bytes());
        let encoded = |bytes: &[u8]| BASE64_STANDARD.encode(bytes);
        Self(format!("SCRAM-SHA-256${iterations}:{}${}:{}", encoded(salt), encoded(&Sha256::digest(client_key)), encoded(&server_key)))
    }

    pub(crate) fn literal(&self) -> String { literal(&self.0) }

    pub(crate) fn secret(&self) -> SecretString { self.0.clone().into() }

    pub(crate) fn accepts(&self, password: &SecretString) -> bool { self.parameters().is_some_and(|(iterations, salt)| Self::derived(password, iterations, &salt) == *self) }

    fn parameters(&self) -> Option<(u32, Vec<u8>)> {
        let (iterations, salt) = self.0.strip_prefix("SCRAM-SHA-256$")?.split_once('$')?.0.split_once(':')?;
        Some((iterations.parse().ok()?, BASE64_STANDARD.decode(salt).ok()?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub(crate) async fn catalog(&self, connection: &mut PgConnection, databases: &[&str], roles: &[&str]) -> Result<ClusterCatalog, sqlx::Error> {
        let accounts = if self.hosting.is_superuser() { "pg_authid" } else { "pg_roles" };
        let query = format!("WITH accounts AS (SELECT * FROM pg_catalog.{accounts} WHERE rolname = ANY($2)) {}, ({}) AS roles", include_str!("ownership.sql"), RoleEntry::QUERY);
        sqlx::query_as(AssertSqlSafe(query)).bind(databases).bind(roles).bind(extensions::PATHS).fetch_one(connection).await
    }

    pub(crate) async fn own_role(&self, connection: &mut PgConnection, role: &str) -> Result<Option<RoleEntry>, PostgresError> {
        match self.catalog(connection, &[], &[role]).await?.roles.remove(role) {
            Some(entry) if entry.claim(self.owner) != Claim::Own => Err(unowned("role", role)),
            entry => Ok(entry),
        }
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
