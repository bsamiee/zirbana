use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{self, OptionFuture};
use futures::stream::{self, StreamExt};
use jiff::SignedDuration;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgDatabaseError, PgSslMode};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, Postgres, Transaction};
use strum::VariantArray;
use validated::Validated;
use zirbana_document::catalog::postgres::{EngineRole, engine_role};

use super::extensions::{Catalogs, ExtensionChange, ExtensionRequest};
use super::{Applied, Capacity, Database, DatabaseStructure, Desired, Home, IDLE, Interruption, Login, MAINTENANCE, Observed, Role, Server, Change, Target, Work, configuration, extensions, pooler, senders};
use crate::error::{Call, PostgresObject, SharesError};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(super) const SUPERUSER: &str = "postgres";
const CLAIM: &str = "zirbana:";
const PENDING_STRUCTURE: &str = "pending structure";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Address<'record> {
    pub server: NonZero<u16>,
    pub pooler: NonZero<u16>,
    pub password: &'record SecretString,
}

impl Address<'_> {
    pub(super) async fn admin(self, database: &str) -> Result<PgConnection, SharesError> { admin(self.server, self.password, database).await }

    pub(super) async fn session<T>(self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, SharesError>) -> Result<T, SharesError> {
        let mut connection = self.admin(database).await?;
        let outcome = run(&mut connection).await;
        let closed = connection.close().await;
        outcome.and_then(|value| closed.map(|()| value).map_err(refused(SUPERUSER, database)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn admin(port: NonZero<u16>, password: &SecretString, database: &str) -> Result<PgConnection, SharesError> {
    let connection = options(port, SUPERUSER, password, database)?.options(MAINTENANCE.iter().copied().chain([("session_preload_libraries", "")]));
    opened(&connection, SUPERUSER, database).await
}

pub(super) async fn databases(connection: &mut PgConnection, names: &[&str]) -> Result<BTreeSet<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT datname::text FROM pg_catalog.pg_database WHERE datname::text = ANY($1)").bind(names).fetch_all(connection).await.map(|rows| rows.into_iter().collect())
}

pub async fn observe(
    address: Address<'_>,
    wanted: &[Desired<'_>],
    held: &BTreeSet<&str>,
    credentials: &BTreeMap<String, &SecretString>,
    bound: NonZero<usize>,
    nofile: u64,
) -> Result<Server, NEVec<SharesError>> {
    const READ: &str = "CREATE TEMPORARY TABLE free (blocks bigint, size bigint); \
         COPY pg_temp.free FROM PROGRAM 'stat --file-system --format=\"%a %S\" \"$PGDATA\"' WITH (DELIMITER ' ')";
    const CAPACITY: &str = "SELECT greatest(blocks * size, 0) AS free, \
         current_setting('max_connections')::int AS max_connections, \
         current_setting('superuser_reserved_connections')::int AS superuser_reserved_connections, \
         current_setting('reserved_connections')::int AS reserved_connections \
         FROM pg_temp.free";
    const ROLES: &str = "SELECT rolname::text AS name, rolcanlogin AS enabled, nullif(rolconnlimit, -1) AS connections, \
        shobj_description(oid, 'pg_authid') AS comment, \
         coalesce(rolvaliduntil <> 'infinity'::timestamptz, false) AS expiring, \
        EXISTS (SELECT FROM pg_stat_activity a WHERE a.usesysid = r.oid) AS active FROM pg_roles r WHERE rolname = ANY($1)";
    #[derive(sqlx::FromRow)]
    struct Measured {
        free: i64,
        max_connections: i32,
        superuser_reserved_connections: i32,
        reserved_connections: i32,
    }
    #[derive(sqlx::FromRow)]
    struct Account {
        name: String,
        enabled: bool,
        connections: Option<i32>,
        comment: Option<String>,
        expiring: bool,
        active: bool,
    }

    async fn probed(address: Address<'_>, credentials: &BTreeMap<String, &SecretString>, account: &Account, required: bool, database: &str, repairing: bool) -> Result<Login, SharesError> {
        let Account { name, enabled, comment, active, expiring, .. } = account;
        let (role, can, claimed, active) = (name.as_str(), *enabled, comment.as_deref() == Some(CLAIM), *active);
        let password = credentials.get(role).copied();
        let (accepted, rejected) = match (claimed, *expiring) {
            (true, false) => (Login::Passed, Login::Refused),
            (true, true) => (Login::Refused, Login::Refused),
            (false, _) => (Login::Adoptable, Login::Occupied),
        };
        match (can, password) {
            (false, _) => Ok(match claimed {
                true if active => Login::Draining,
                true => Login::Retired,
                false => Login::Occupied,
            }),
            (true, _) if !required => Ok(if claimed { Login::Passed } else { Login::Occupied }),
            (true, None) => Ok(rejected),
            (true, Some(password)) => match connected(address.server, role, password, database).await {
                Ok(probe) => probe.close().await.map(|()| accepted).map_err(refused(role, database)),
                Err(failed) => match &failed {
                    SharesError::Postgres { source, .. } => {
                        let Some(answer) = source.as_database_error() else { return Err(failed) };
                        let code = answer.code();
                        let routine = answer.try_downcast_ref::<PgDatabaseError>().and_then(PgDatabaseError::routine);
                        match (code.as_deref(), routine) {
                            (Some("28P01"), _) => Ok(rejected),
                            (Some("42501"), Some("CheckMyDatabase")) if claimed => Ok(accepted),
                            (Some("53300"), Some("InitializeSessionUserId" | "CheckMyDatabase")) => Ok(accepted),
                            (_, Some("internal_load_library")) if repairing => Ok(accepted),
                            _ => Err(failed),
                        }
                    }
                    _ => Err(failed),
                },
            },
        }
    }
    async fn inside(address: Address<'_>, spelling: &str, wanted: Option<&Desired<'_>>, catalogs: &Catalogs) -> Result<(Database, Vec<ExtensionChange>, bool), SharesError> {
        #[derive(sqlx::FromRow)]
        struct Seen {
            owner: String,
            comment: Option<String>,
            temp: Option<i32>,
            related: bool,
        }
        #[derive(sqlx::FromRow)]
        struct Schema {
            used: bool,
            senders: Vec<String>,
        }
        #[derive(sqlx::FromRow)]
        struct Queued {
            name: String,
            stream: bool,
            receiver: Option<String>,
            retention: i64,
            senders: Vec<String>,
        }
        const DATABASE: &str = "WITH RECURSIVE runtime AS (SELECT oid FROM pg_roles WHERE rolname IN (current_database(), $1)), \
             bounds AS (SELECT s.setrole, c FROM pg_db_role_setting s CROSS JOIN LATERAL unnest(s.setconfig) c \
                        WHERE s.setdatabase = (SELECT oid FROM pg_database WHERE datname = current_database()) AND s.setrole IN (SELECT oid FROM runtime)), \
             extension_members(classid, oid) AS ( \
                 SELECT d.classid, d.objid FROM pg_depend d WHERE d.refclassid = 'pg_extension'::regclass AND d.deptype = 'e' \
                 UNION SELECT d.classid, d.objid FROM extension_members e JOIN pg_depend d ON d.refclassid = e.classid AND d.refobjid = e.oid \
                 WHERE d.deptype = 'i' \
             ), objects(classid, oid, namespace) AS ( \
                 SELECT 'pg_class'::regclass, oid, relnamespace FROM pg_class WHERE relkind IN ('r', 'p', 'v', 'm', 'f', 'S') AND relpersistence <> 't' \
                 UNION ALL SELECT 'pg_proc'::regclass, oid, pronamespace FROM pg_proc \
                 UNION ALL SELECT 'pg_type'::regclass, oid, typnamespace FROM pg_type WHERE typtype IN ('d', 'e', 'r') \
                     OR (typtype = 'c' AND EXISTS (SELECT FROM pg_class r WHERE r.oid = typrelid AND r.relkind = 'c')) \
             ) \
             SELECT pg_get_userbyid(d.datdba)::text AS owner, shobj_description(d.oid, 'pg_database') AS comment, \
             (SELECT min(temp) FROM (SELECT substring(c FROM '^temp_file_limit=([0-9]+)$')::int AS temp, c FROM bounds) settings \
              HAVING count(temp) = 2 AND min(temp) = max(temp) AND count(*) FILTER (WHERE c = $2) = 2) AS temp, \
             EXISTS (SELECT FROM objects o JOIN pg_namespace s ON s.oid = o.namespace \
             WHERE NOT pg_catalog.starts_with(s.nspname, 'pg_') AND s.nspname NOT IN ('information_schema', 'zirbana') \
             AND NOT EXISTS (SELECT FROM extension_members e WHERE e.classid = o.classid AND e.oid = o.oid)) AS related \
             FROM pg_database d WHERE d.datname = current_database()";
        const USED: &str = "SELECT coalesce((SELECT has_schema_privilege(r.oid, 'zirbana', 'USAGE') \
             AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
             AND EXISTS (SELECT FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE']) p WHERE NOT has_table_privilege(r.oid, c.oid, p))) \
             AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND CASE WHEN c.relkind = 'S' THEN \
                 NOT (has_sequence_privilege(r.oid, c.oid, 'USAGE') AND has_sequence_privilege(r.oid, c.oid, 'SELECT')) END) \
             AND NOT EXISTS (SELECT FROM pg_proc f WHERE f.pronamespace = 'zirbana'::regnamespace AND NOT has_function_privilege(r.oid, f.oid, 'EXECUTE')) \
             FROM pg_roles r WHERE r.rolname = current_database()), false) AS used, \
             ARRAY(SELECT r.rolname::text FROM pg_roles r WHERE NOT r.rolsuper AND has_database_privilege(r.oid, current_database(), 'CONNECT') \
             AND has_schema_privilege(r.oid, 'zirbana', 'USAGE') AND has_function_privilege(r.oid, to_regproc('zirbana.send'), 'EXECUTE') \
             AND has_function_privilege(r.oid, to_regproc('zirbana.emit'), 'EXECUTE')) AS senders";
        const ROWS: &str = "SELECT name, stream, receiver, (extract(epoch FROM retention) * 1000000)::bigint AS retention, senders FROM zirbana.queue";
        let within = refused(SUPERUSER, spelling);
        let mut connection = address.admin(spelling).await?;
        let idle = format!("idle_in_transaction_session_timeout={IDLE}");
        let query = sqlx::query_as::<_, Seen>(DATABASE).bind(engine_role(spelling, EngineRole::Reader)).bind(idle);
        let Seen { owner, comment, temp, related } = query.fetch_one(&mut connection).await.map_err(&within)?;
        let granted = grants(&mut connection, spelling).await.map_err(&within)?.is_empty();
        let schema = zirbana_worker::postgres::schema::schema_current(&mut connection).await.map_err(|source| SharesError::Work { database: spelling.to_owned(), source })?;
        let work = match schema {
            Some(true) => {
                let Schema { used, senders: permitted } = sqlx::query_as::<_, Schema>(USED).fetch_one(&mut connection).await.map_err(&within)?;
                let rows = sqlx::query_as::<_, Queued>(ROWS).fetch_all(&mut connection).await.map_err(&within)?;
                let rows = rows.into_iter().map(|Queued { name, stream, receiver, retention: micros, senders }| {
                    let retention = SignedDuration::from_micros(micros);
                    let home = match receiver {
                        Some(app) => Home::There { receiver: app },
                        None => Home::Here { retention, senders: senders.into_iter().collect() },
                    };
                    super::Row { name, stream, home }
                });
                Some(Work { current: true, rows: rows.collect(), used, senders: permitted.into_iter().collect() })
            }
            Some(false) => Some(Work::default()),
            None => None,
        };
        let changes = match wanted.filter(|share| !share.extensions.is_empty()) {
            Some(share) => extensions::observed(catalogs, &mut connection, spelling, ExtensionRequest { extensions: share.extensions, settings: share.settings }).await?,
            None => Vec::new(),
        };
        let pending = comment.as_deref().and_then(|text| text.strip_suffix(configuration::PENDING_SETTINGS));
        let repairing = match wanted {
            Some(share) => configuration::settings_drift(&mut connection, spelling, share.settings).await?,
            None => false,
        };
        let settings_drift = pending.is_some() || repairing || !changes.is_empty() && wanted.is_some_and(|share| share.settings.keys().any(|name| name.contains('.')));
        connection.close().await.map_err(within)?;
        let mark = pending.or(comment.as_deref()).and_then(|text| text.strip_prefix(CLAIM));
        let structure = match (mark, related) {
            (Some(PENDING_STRUCTURE), _) => DatabaseStructure::Pending,
            (None | Some(""), true) => DatabaseStructure::Existing,
            (None | Some(""), false) => DatabaseStructure::Empty,
            (Some(digest), _) => DatabaseStructure::Applied(digest.to_owned()),
        };
        Ok((Database { owner, structure, claimed: mark.is_some(), settings_drift, granted, temp, work }, changes, repairing))
    }
    enum Inspection<'share> {
        Database { spelling: &'share str, request: Option<&'share Desired<'share>> },
        Login { role: &'share str, tenant: &'share str },
    }
    async fn inspected(
        address: Address<'_>,
        credentials: &BTreeMap<String, &SecretString>,
        inspection: Inspection<'_>,
        accounts: Vec<(&Account, bool)>,
        catalogs: &Catalogs,
    ) -> Validated<(String, (Observed, Vec<ExtensionChange>)), SharesError> {
        let (name, tenant, database_answer) = match inspection {
            Inspection::Database { spelling, request } => (spelling, spelling, inside(address, spelling, request, catalogs).await.map(Some)),
            Inspection::Login { role, tenant } => (role, tenant, Ok(None)),
        };
        let repairing = database_answer.as_ref().is_ok_and(|held| held.as_ref().is_some_and(|(_, _, repairing)| *repairing));
        let probes = accounts.into_iter().map(async |(account, required)| {
            let login = probed(address, credentials, account, required, tenant, repairing).await?;
            Ok((account.name.clone(), Role { login, connections: account.connections }))
        });
        let accounts_answer = future::join_all(probes).await;
        let logins = accounts_answer.into_iter().collect::<Validated<BTreeMap<_, _>, _>>();
        logins.map2(Validated::from(database_answer), |observed_roles, held| {
            let (observed_database, changes) = held.map_or_else(
                || (None, Vec::new()),
                |(seen, changes, _)| {
                    let structure = match &seen.structure {
                        DatabaseStructure::Existing if seen.owner == engine_role(name, EngineRole::Migrator) && observed_roles.get(&seen.owner).is_some_and(|role| role.login.claimed()) =>
                            DatabaseStructure::Pending,
                        _ => seen.structure,
                    };
                    (Some(Database { structure, ..seen }), changes)
                },
            );
            (name.to_owned(), (Observed { roles: observed_roles, database: observed_database }, changes))
        })
    }
    let asked = wanted.iter().map(|share| share.spelling).collect::<BTreeSet<_>>();
    let required = wanted
        .iter()
        .flat_map(|share| {
            let spelling = share.spelling;
            iter::once(spelling.to_owned())
                .chain(iter::once(engine_role(spelling, EngineRole::Reader)))
                .chain(share.folder.map(|_| engine_role(spelling, EngineRole::Migrator)))
                .chain(super::roles(spelling, share.work))
        })
        .collect::<BTreeSet<_>>();
    let admitted = &wanted.iter().flat_map(|share| senders(share.work)).collect::<BTreeSet<_>>() - &asked;
    let spellings = asked.union(held).copied().collect::<BTreeSet<_>>();
    let engine = |spelling: &str| EngineRole::VARIANTS.iter().map(move |&role| engine_role(spelling, role)).collect::<Vec<_>>();
    let auxiliary = spellings.iter().flat_map(|spelling| engine(spelling)).collect::<BTreeSet<_>>();
    let database_names = spellings.iter().copied().filter(|spelling| !auxiliary.contains(*spelling) && !admitted.contains(spelling)).collect::<Vec<_>>();
    let owned = database_names.iter().copied().map(|database| (database, iter::once(database.to_owned()).chain(engine(database)).collect::<Vec<_>>()));
    let entries = iter::chain(owned, admitted.iter().map(|&sender| (sender, vec![sender.to_owned()]))).collect::<Vec<_>>();
    let names = entries.iter().flat_map(|(_, roles)| roles).map(String::as_str).collect::<Vec<_>>();
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = address.admin(SUPERUSER).await?;
    sqlx::raw_sql(READ).execute(&mut admin).await.map_err(&administered)?;
    let measured = sqlx::query_as::<_, Measured>(CAPACITY).fetch_one(&mut admin).await.map_err(&administered)?;
    let Measured { free, max_connections, superuser_reserved_connections, reserved_connections } = measured;
    let capacity = Capacity {
        max_connections: max_connections.cast_unsigned(),
        superuser_reserved_connections: superuser_reserved_connections.cast_unsigned(),
        reserved_connections: reserved_connections.cast_unsigned(),
        nofile,
    };
    let accounts = sqlx::query_as::<_, Account>(ROLES).bind(&names).fetch_all(&mut admin).await.map_err(&administered)?;
    let existing = databases(&mut admin, &database_names).await.map_err(&administered)?;
    admin.close().await.map_err(administered)?;
    let catalogs = Catalogs::default();
    let missing = wanted
        .iter()
        .filter(|share| !share.extensions.is_empty() && !existing.contains(share.spelling))
        .map(|share| (share.spelling, ExtensionRequest { extensions: share.extensions, settings: share.settings }))
        .collect();
    let proposed = extensions::uncreated(address.server, address.password, &catalogs, missing).await;
    let pooled =
        OptionFuture::from(accounts.iter().any(|account| !account.enabled && account.comment.as_deref() == Some(CLAIM)).then(|| pooler::users(address))).await.transpose()?.unwrap_or_default();
    let login_accounts = accounts.into_iter().map(|account| (account.name.clone(), Account { active: account.active || pooled.contains(&account.name), ..account })).collect::<BTreeMap<_, _>>();
    let requests = wanted.iter().rev().map(|share| (share.spelling, share)).collect::<BTreeMap<_, _>>();
    let homes = wanted
        .iter()
        .rev()
        .filter(|share| existing.contains(share.spelling))
        .flat_map(|share| senders(share.work).into_iter().filter(|role| admitted.contains(role)).map(move |role| (role, share.spelling)))
        .collect::<BTreeMap<_, _>>();
    let (known_logins, required_roles) = (&login_accounts, &required);
    let answers = stream::iter(entries)
        .map(|(name, roles)| {
            let target = if existing.contains(name) {
                Inspection::Database { spelling: name, request: requests.get(name).copied() }
            } else {
                Inspection::Login { role: name, tenant: homes.get(name).copied().unwrap_or(SUPERUSER) }
            };
            let probes = roles.into_iter().filter_map(move |role| known_logins.get(&role).map(|account| (account, required_roles.contains(&role))));
            inspected(address, credentials, target, probes.collect(), &catalogs)
        })
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let observed = answers.into_iter().collect::<Validated<Vec<_>, _>>();
    let (shares, changes) = observed
        .map2(proposed, |live, mut changes| {
            let shares = live
                .into_iter()
                .map(|(name, (share, actions))| {
                    if !actions.is_empty() {
                        changes.insert(name.clone(), actions);
                    }
                    (name, share)
                })
                .collect::<BTreeMap<_, _>>();
            (shares, changes)
        })
        .ok()?;
    let roles = required.into_iter().filter_map(|role| {
        shares.values().any(|seen| seen.roles.get(&role).is_some_and(|held| held.login == Login::Occupied)).then_some(SharesError::Occupied { kind: PostgresObject::Role, name: role })
    });
    let occupied = wanted.iter().filter_map(|share| {
        let spelling = share.spelling;
        let seen = shares.get(spelling)?;
        let held = seen.database.as_ref()?;
        let authority = [spelling.to_owned(), engine_role(spelling, EngineRole::Migrator)].contains(&held.owner)
            && seen.roles.get(&held.owner).is_some_and(|role| role.login.claimed() || role.login == Login::Adoptable);
        (!held.claimed && !authority).then(|| SharesError::Occupied { kind: PostgresObject::Database, name: spelling.to_owned() })
    });
    let errors = roles.chain(occupied).collect::<Vec<_>>();
    NEVec::try_from_vec(errors).map_or(Ok(()), Err)?;
    Ok(Server { free: free.cast_unsigned(), capacity, extension_changes: changes, shares })
}

pub async fn apply<'step, 'credentials>(
    address: Address<'_>,
    steps: &'step [Change],
    credential: &(dyn Fn(&str) -> Result<&'credentials SecretString, SharesError> + Sync),
) -> BTreeMap<Target<'step>, Applied<'step>> {
    async fn run<'credentials>(credential: &(dyn Fn(&str) -> Result<&'credentials SecretString, SharesError> + Sync), address: Address<'_>, step: &Change) -> Result<(), SharesError> {
        let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
        let admin = |database, statements| administered(address, database, statements);
        let login = async |template, role: &String| {
            let password = credential(role)?;
            administered(address, SUPERUSER, vec![format(template).bind(role).bind(password.expose_secret()).bind(CLAIM)]).await
        };
        match step {
            Change::CreateRole { role } => login("SELECT format('CREATE ROLE %1$I LOGIN PASSWORD %2$L; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::text, $3::text)", role).await,
            Change::ResetPassword { role } | Change::EnableLogin { role } =>
                login("SELECT format('ALTER ROLE %1$I LOGIN PASSWORD %2$L VALID UNTIL ''infinity''; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::text, $3::text)", role).await,
            Change::CreateDatabase { name, owner } => {
                let mut connection = address.admin(SUPERUSER).await?;
                let statement = format("SELECT format('CREATE DATABASE %I OWNER %I', $1::text, $2::text)").bind(name).bind(owner);
                issued(&mut connection, statement).await.map_err(refused(SUPERUSER, SUPERUSER))
            }
            Change::Own { database, owner } => admin(SUPERUSER, vec![format("SELECT format('ALTER DATABASE %I OWNER TO %I', $1::text, $2::text)").bind(database).bind(owner)]).await,
            Change::Limit { role, connections } => admin(
                SUPERUSER,
                vec![format("SELECT format('ALTER ROLE %1$I CONNECTION LIMIT %2$s; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::int, $3::text)").bind(role).bind(*connections).bind(CLAIM)],
            ).await,
            Change::Bound { database, temp } => {
                let reader = engine_role(database, EngineRole::Reader);
                let bounds = [database.clone(), reader].into_iter().flat_map(|role| {
                    [
                        format("SELECT format('ALTER ROLE %I IN DATABASE %I SET idle_in_transaction_session_timeout = %L', $1::text, $2::text, $3::text)").bind(role.clone()).bind(database).bind(IDLE),
                        format("SELECT format('ALTER ROLE %I IN DATABASE %I SET temp_file_limit = %s', $1::text, $2::text, $3::int)").bind(role).bind(database).bind(*temp),
                    ]
                });
                admin(database, bounds.collect()).await
            }
            Change::Queue { database, row: super::Row { name, stream, home } } => {
                let statement = match home {
                    Home::Here { retention, senders } => sqlx::query("SELECT zirbana.home($1, $2, $3, $4)")
                        .bind(name).bind(*stream).bind(retention.unsigned_abs()).bind(senders.iter().map(String::as_str).collect::<Vec<_>>()),
                    Home::There { receiver } => sqlx::query(
                        "INSERT INTO zirbana.queue (name, stream, receiver) VALUES ($1, $2, $3) \
                         ON CONFLICT (name) DO UPDATE SET stream = excluded.stream, receiver = excluded.receiver",
                    ).bind(name).bind(*stream).bind(receiver),
                };
                address.session(database, async |connection| statement.execute(connection).await.map(drop).map_err(refused(SUPERUSER, database))).await
            }
            Change::Use { database, role } => {
                let used = [
                    "SELECT format('GRANT USAGE ON SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA zirbana TO %I', $1::text)",
                ];
                admin(database, used.into_iter().map(|template| format(template).bind(role)).collect()).await
            }
            Change::Send { database, role } => admin(
                database,
                vec![
                    format("SELECT format('GRANT CONNECT ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(role),
                    format("SELECT format('GRANT USAGE ON SCHEMA zirbana TO %I', $1::text)").bind(role),
                    format("SELECT format('GRANT EXECUTE ON FUNCTION zirbana.send, zirbana.emit TO %I', $1::text)").bind(role),
                ],
            ).await,
            Change::Apply { .. } => Ok(()),
            Change::Grant { database, structured } => {
                let on = refused(SUPERUSER, database);
                let mut connection = address.admin(database).await?;
                let mut transaction = connection.begin().await.map_err(&on)?;
                reconcile_grants(&mut transaction, database).await.map_err(&on)?;
                let mark = sqlx::query_scalar::<Postgres, String>(
                    "WITH held AS (SELECT datname, coalesce(shobj_description(oid, 'pg_database'), '') AS comment FROM pg_database WHERE datname = $1) \
                     SELECT format('COMMENT ON DATABASE %I IS %L', datname, \
                        CASE WHEN starts_with(comment, $2) AND comment NOT IN ($2, $2 || $5) THEN comment
                             ELSE $2 || CASE WHEN $3 THEN $4 ELSE '' END || CASE WHEN right(comment, length($5)) = $5 THEN $5 ELSE '' END END) FROM held",
                )
                .bind(database)
                .bind(CLAIM)
                .bind(*structured)
                .bind(PENDING_STRUCTURE)
                .bind(configuration::PENDING_SETTINGS);
                issued(&mut transaction, mark).await.map_err(&on)?;
                transaction.commit().await.map_err(&on)?;
                connection.close().await.map_err(on)
            }
            Change::Retire { role } => {
                let on = refused(SUPERUSER, SUPERUSER);
                let mut admin = address.admin(SUPERUSER).await?;
                let disabled = sqlx::query_scalar("SELECT format('ALTER ROLE %I NOLOGIN', $1::text)").bind(role);
                issued(&mut admin, disabled).await.map_err(&on)?;
                pooler::drained(address, role).await?;
                sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = $1").bind(role).execute(&mut admin).await.map_err(&on)?;
                admin.close().await.map_err(on)
            }
            Change::Extensions { database, extensions } => address.session(database, async |connection| extensions::reconcile(connection, database, extensions).await).await,
            Change::Configure { database, settings } => address.session(database, async |connection| {
                match configuration::configured(connection, database, settings).await? {
                    true => {
                        pooler::reconnect(address, database).await?;
                        configuration::pending(connection, database, false).await.map_err(refused(SUPERUSER, database))
                    }
                    false => Ok(()),
                }
            }).await,
            Change::Install { database, mover: role } => {
                let password = credential(role)?;
                let grant = format("SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(role);
                administered(address, database, vec![grant]).await?;
                let on = refused(role, database);
                let options = options(address.server, role, password, database)?.options(MAINTENANCE.iter().copied());
                let mut connection = opened(&options, role, database).await?;
                zirbana_worker::postgres::schema::install(&mut connection, []).await.map_err(|source| SharesError::Work { database: database.to_owned(), source })?;
                connection.close().await.map_err(on)
            }
        }
    }
    let custom = steps
        .iter()
        .filter_map(|step| match step {
            Change::Configure { database, settings } if settings.keys().any(|name| name.contains('.')) => Some((database, step)),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    let plans = zirbana_document::error::grouped::<_, _, Vec<_>>(steps.iter().flat_map(|step| {
            let activated = match step {
                Change::Extensions { database, .. } => custom.get(database).copied(),
                _ => None,
            };
            [Some(step), activated].into_iter().flatten().map(|step| (step.target(), [step]))
        }));
    let (roles, databases): (Vec<_>, Vec<_>) = plans.into_iter().partition(|(target, _)| matches!(target, Target::Role(_)));
    let apply = async |steps: Vec<&'step Change>| {
        let mut completed = Vec::with_capacity(steps.len());
        for step in steps.into_iter().filter(|step| !matches!(step, Change::Apply { .. })) {
            match run(credential, address, step).await {
                Ok(()) => completed.push(step),
                Err(error) => return Applied { completed, interruption: Some(Interruption::Failed { operation: step, error: NEVec::new(error) }) },
            }
        }
        Applied { completed, interruption: None }
    };
    let mut outcomes = stream::iter(roles).then(async |(role, operations)| (role, apply(operations).await)).collect::<BTreeMap<_, _>>().await;
    let failed_roles = outcomes
        .iter()
        .filter_map(|(target, outcome)| match (target, &outcome.interruption) {
            (Target::Role(role), Some(_)) => Some(*role),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let databases = stream::iter(databases).then(async |(target, operations): (Target<'step>, Vec<&'step Change>)| {
        let blocked = match target {
            Target::Database(database) => {
                let roles = operations.iter().filter_map(|step| match step {
                    Change::CreateDatabase { owner, .. } | Change::Own { owner, .. } => Some(owner.as_str()),
                    Change::Install { mover, .. } => Some(mover.as_str()),
                    Change::Send { role, .. } => Some(role.as_str()),
                    _ => None,
                });
                let generated = EngineRole::VARIANTS.iter().map(|&kind| engine_role(database, kind));
                iter::once(database.to_owned()).chain(generated).chain(roles.map(str::to_owned)).find(|role| failed_roles.contains(role.as_str()))
            }
            Target::Role(_) => None,
        };
        let applied = match blocked {
            Some(role) => Applied { completed: Vec::new(), interruption: Some(Interruption::Blocked { role }) },
            None => apply(operations).await,
        };
        (target, applied)
    });
    outcomes.extend(databases.collect::<Vec<_>>().await);
    outcomes
}

pub async fn recorded_structure(address: Address<'_>, database: &str, digest: &str) -> Result<(), NEVec<SharesError>> {
    let on = refused(SUPERUSER, database);
    let mut connection = address.admin(database).await?;
    let mut transaction = connection.begin().await.map_err(&on)?;
    reconcile_grants(&mut transaction, database).await.map_err(&on)?;
    let comment = sqlx::query_scalar(
        "SELECT pg_catalog.format('COMMENT ON DATABASE %I IS %L', datname,
            CASE WHEN pg_catalog.right(pg_catalog.shobj_description(oid, 'pg_database'), pg_catalog.length($3)) = $3 THEN $2 || $3 ELSE $2 END)
         FROM pg_catalog.pg_database WHERE datname = $1",
    )
    .bind(database)
    .bind(format!("{CLAIM}{digest}"))
    .bind(configuration::PENDING_SETTINGS);
    issued(&mut transaction, comment).await.map_err(&on)?;
    transaction.commit().await.map_err(&on)?;
    connection.close().await.map_err(on)?;
    Ok(())
}

async fn grants(connection: &mut PgConnection, database: &str) -> Result<Vec<(i32, String)>, sqlx::Error> {
    let auxiliary = [EngineRole::Migrator, EngineRole::Mover].map(|role| engine_role(database, role));
    sqlx::query_as(include_str!("grants.sql")).bind(database).bind(engine_role(database, EngineRole::Reader)).bind(&auxiliary).bind(CLAIM).fetch_all(connection).await
}

pub(super) async fn reconcile_grants(transaction: &mut Transaction<'_, Postgres>, database: &str) -> Result<(), sqlx::Error> {
    let mut pending = grants(transaction, database).await?;
    for phase in [1, 2] {
        let (selected, remaining): (Vec<_>, Vec<_>) = pending.into_iter().partition(|(priority, _)| *priority == phase);
        pending = remaining;
        if !selected.is_empty() {
            for (_, statement) in selected {
                sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut **transaction).await?;
            }
            pending = grants(transaction, database).await?;
        }
    }
    let delegated = pending.iter().filter(|(priority, _)| *priority == 3).cloned().collect::<Vec<_>>();
    for revoke in delegated {
        if pending.contains(&revoke) {
            sqlx::raw_sql(AssertSqlSafe(revoke.1)).execute(&mut **transaction).await?;
            pending = grants(transaction, database).await?;
        }
    }
    for (_, statement) in pending {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut **transaction).await?;
    }
    Ok(())
}

pub fn mover(port: NonZero<u16>, database: &str, password: &SecretString) -> Result<zirbana_worker::postgres::maintenance::Mover, SharesError> {
    let role = engine_role(database, EngineRole::Mover);
    options(port, &role, password, database).map(|connection| zirbana_worker::postgres::maintenance::Mover::new(connection.options(MAINTENANCE.iter().copied())))
}

fn options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, SharesError> {
    let options = PgConnectOptions::new_without_pgpass().host(&Ipv4Addr::LOCALHOST.to_string()).hostaddr(Ipv4Addr::LOCALHOST).port(port.get());
    let options = options.username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable).application_name(env!("CARGO_PKG_NAME"));
    options.get_options().is_none().then_some(options).ok_or(SharesError::Options)
}

pub(super) async fn connected(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, SharesError> {
    let options = options(port, role, password, database)?;
    opened(&options, role, database).await
}

async fn opened(options: &PgConnectOptions, role: &str, database: &str) -> Result<PgConnection, SharesError> {
    let call = Call::Postgres { role: role.to_owned(), database: database.to_owned() };
    PgConnection::connect_with(options).await.map_err(|source| SharesError::Postgres { call, source: Box::new(source) })
}

pub(super) async fn administered(address: Address<'_>, database: &str, statements: Vec<QueryScalar<'_, Postgres, String, PgArguments>>) -> Result<(), SharesError> {
    let on = refused(SUPERUSER, database);
    let mut connection = address.admin(database).await?;
    let mut transaction = connection.begin().await.map_err(&on)?;
    for statement in statements {
        issued(&mut transaction, statement).await.map_err(&on)?;
    }
    transaction.commit().await.map_err(on)
}

pub(super) async fn issued(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    let written = statement.fetch_one(&mut *connection).await?;
    connection.execute(sqlx::raw_sql(AssertSqlSafe(written))).await.map(drop)
}

pub(super) fn refused(role: &str, database: &str) -> impl Fn(sqlx::Error) -> SharesError {
    let call = Call::Postgres { role: role.to_owned(), database: database.to_owned() };
    move |source| SharesError::Postgres { call: call.clone(), source: Box::new(source) }
}
