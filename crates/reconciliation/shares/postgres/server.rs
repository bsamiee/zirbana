use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgBindIterExt, PgConnectOptions, PgDatabaseError, PgSslMode};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, Postgres, Transaction};
use strum::VariantArray;
use validated::Validated;
use zirbana_document::catalog::postgres::{EngineRole, engine_role};
use zirbana_worker::postgres::schema::{self, Destination, Route, Topology};
use zirbana_worker::protocol::Channel;

use super::extensions::{Catalogs, ExtensionChange, ExtensionRequest};
use super::{
    Applied, Capacity, Change, Database, DatabaseStructure, Desired, Home, IDLE, Interruption, Login, MAINTENANCE, Observed, Role, Server, Target, Work, configuration, extensions, pooler, senders,
};
use crate::error::{Call, PostgresObject, ShareFailure};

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
    pub(super) async fn admin(self, database: &str) -> Result<PgConnection, ShareFailure> { admin(self.server, self.password, database).await }

    pub(super) async fn session<T>(self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, ShareFailure>) -> Result<T, ShareFailure> {
        finish(self.admin(database).await?, SUPERUSER, database, run).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn admin(port: NonZero<u16>, password: &SecretString, database: &str) -> Result<PgConnection, ShareFailure> {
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
    free: Option<u64>,
) -> Result<Server, NEVec<ShareFailure>> {
    const CAPACITY: &str = "SELECT current_setting('max_connections')::int AS maximum, \
         current_setting('superuser_reserved_connections')::int AS superusers, \
         current_setting('reserved_connections')::int AS reserved";
    const ROLES: &str = "SELECT rolname::text AS name, rolcanlogin AS enabled, nullif(rolconnlimit, -1) AS connections, \
        shobj_description(oid, 'pg_authid') AS comment, \
         coalesce(rolvaliduntil <> 'infinity'::timestamptz, false) AS expiring, \
        EXISTS (SELECT FROM pg_stat_activity a WHERE a.usesysid = r.oid) AS active FROM pg_roles r WHERE rolname = ANY($1)";
    #[derive(sqlx::FromRow)]
    struct Measured {
        maximum: i32,
        superusers: i32,
        reserved: i32,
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

    async fn probed(address: Address<'_>, credentials: &BTreeMap<String, &SecretString>, account: &Account, required: bool, database: &str, repairing: bool) -> Result<Login, ShareFailure> {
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
                    ShareFailure::Postgres { source, .. } => match login_error(source) {
                        Some(("28P01", _)) => Ok(rejected),
                        Some(("42501", Some("CheckMyDatabase"))) if claimed => Ok(accepted),
                        Some(("53300", Some("InitializeSessionUserId" | "CheckMyDatabase"))) => Ok(accepted),
                        Some((_, Some("internal_load_library"))) if repairing => Ok(accepted),
                        _ => Err(failed),
                    },
                    _ => Err(failed),
                },
            },
        }
    }
    async fn inside(address: Address<'_>, spelling: &str, wanted: Option<&Desired<'_>>, catalogs: &Catalogs) -> Result<(Database, Vec<ExtensionChange>, bool), ShareFailure> {
        #[derive(sqlx::FromRow)]
        struct Seen {
            owner: String,
            comment: Option<String>,
            temp: Option<i32>,
            related: bool,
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
              HAVING count(temp) = 2 AND min(temp) = max(temp) AND (count(*) FILTER (WHERE c = $2) = 2 OR EXISTS ( \
                  SELECT FROM pg_db_role_setting defaults CROSS JOIN LATERAL unnest(defaults.setconfig) entry \
                  WHERE defaults.setdatabase = d.oid AND defaults.setrole = 0 AND starts_with(entry, 'idle_in_transaction_session_timeout=') \
              ))) AS temp, \
             EXISTS (SELECT FROM objects o JOIN pg_namespace s ON s.oid = o.namespace \
             WHERE NOT pg_catalog.starts_with(s.nspname, 'pg_') AND s.nspname NOT IN ('information_schema', 'zirbana') \
             AND NOT EXISTS (SELECT FROM extension_members e WHERE e.classid = o.classid AND e.oid = o.oid)) AS related \
             FROM pg_database d WHERE d.datname = current_database()";
        let within = refused(SUPERUSER, spelling);
        let idle = format!("idle_in_transaction_session_timeout={IDLE}");
        address
            .session(spelling, async |connection| {
                let query = sqlx::query_as::<_, Seen>(DATABASE).bind(engine_role(spelling, EngineRole::Reader)).bind(idle);
                let Seen { owner, comment, temp, related } = query.fetch_one(&mut *connection).await.map_err(&within)?;
                let granted = grants(&mut *connection, spelling, &[]).await.map_err(&within)?.is_empty();
                let work = schema::inspect_topology(&mut *connection, spelling, &EngineRole::VARIANTS.iter().map(|&role| engine_role(spelling, role)).collect::<Vec<_>>(), CLAIM)
                    .await
                    .map_err(|source| ShareFailure::Work { database: spelling.to_owned(), source })?
                    .map(|Topology { current, routes, used, senders: permitted, sender_grants }| Work {
                        current,
                        rows: routes
                            .into_iter()
                            .map(|Route { name, channel, destination }| {
                                let home = match destination {
                                    Destination::Here { retention, senders } => Home::Here { retention, senders: senders.into_iter().collect() },
                                    Destination::Remote { receiver } => Home::There { receiver },
                                };
                                super::Row { name, stream: channel == Channel::Stream, home }
                            })
                            .collect(),
                        used,
                        senders: permitted.into_iter().collect(),
                        sender_grants: sender_grants.into_iter().collect(),
                    });
                let changes = match wanted.filter(|share| !share.extensions.is_empty()) {
                    Some(share) => extensions::observed(catalogs, &mut *connection, spelling, ExtensionRequest { extensions: share.extensions, settings: share.settings }).await?,
                    None => Vec::new(),
                };
                let pending = comment.as_deref().and_then(|text| text.strip_suffix(configuration::PENDING_SETTINGS));
                let (repairing, extension_path) = match wanted {
                    Some(share) => configuration::settings_drift(&mut *connection, spelling, share.settings).await?,
                    None => (false, None),
                };
                let settings_drift = pending.is_some() || repairing || !changes.is_empty() && wanted.is_some_and(|share| share.settings.keys().any(|name| name.contains('.')));
                let mark = pending.or(comment.as_deref()).and_then(|text| text.strip_prefix(CLAIM));
                let structure = match (mark, related) {
                    (Some(PENDING_STRUCTURE), _) => DatabaseStructure::Pending,
                    (None | Some(""), true) => DatabaseStructure::Existing,
                    (None | Some(""), false) => DatabaseStructure::Empty,
                    (Some(digest), _) => DatabaseStructure::Applied(digest.to_owned()),
                };
                Ok((Database { owner, structure, claimed: mark.is_some(), settings_drift, extension_path, granted, temp, work }, changes, repairing))
            })
            .await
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
    ) -> Validated<(String, (Observed, Vec<ExtensionChange>)), ShareFailure> {
        let (name, tenant, database_answer) = match inspection {
            Inspection::Database { spelling, request } => (spelling, spelling, inside(address, spelling, request, catalogs).await.map(Some)),
            Inspection::Login { role, tenant } => (role, tenant, Ok(None)),
        };
        let repairing = database_answer.as_ref().is_ok_and(|held| held.as_ref().is_some_and(|(_, _, repairing)| *repairing));
        let probes = stream::iter(accounts).then(async |(account, required)| {
            let login = probed(address, credentials, account, required, tenant, repairing).await?;
            Ok((account.name.clone(), Role { login, connections: account.connections }))
        });
        let accounts_answer = probes.collect::<Vec<_>>().await;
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
    let (capacity, accounts, existing, catalogs) = address
        .session(SUPERUSER, async |admin| {
            let measured = sqlx::query_as::<_, Measured>(CAPACITY).fetch_one(&mut *admin).await.map_err(&administered)?;
            let Measured { maximum, superusers, reserved } = measured;
            let capacity = Capacity { max_connections: maximum.cast_unsigned(), superuser_reserved_connections: superusers.cast_unsigned(), reserved_connections: reserved.cast_unsigned(), nofile };
            let accounts = sqlx::query_as::<_, Account>(ROLES).bind(&names).fetch_all(&mut *admin).await.map_err(&administered)?;
            let existing = databases(&mut *admin, &database_names).await.map_err(&administered)?;
            let catalogs = Catalogs::read(&mut *admin).await.map_err(&administered)?;
            Ok((capacity, accounts, existing, catalogs))
        })
        .await?;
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
        shares.values().any(|seen| seen.roles.get(&role).is_some_and(|account| account.login == Login::Occupied)).then_some(ShareFailure::Occupied { kind: PostgresObject::Role, name: role })
    });
    let occupied = wanted.iter().filter_map(|share| {
        let spelling = share.spelling;
        let seen = shares.get(spelling)?;
        let database = seen.database.as_ref()?;
        let authority = [spelling.to_owned(), engine_role(spelling, EngineRole::Migrator)].contains(&database.owner)
            && seen.roles.get(&database.owner).is_some_and(|role| role.login.claimed() || role.login == Login::Adoptable);
        (!database.claimed && !authority).then(|| ShareFailure::Occupied { kind: PostgresObject::Database, name: spelling.to_owned() })
    });
    let errors = roles.chain(occupied).collect::<Vec<_>>();
    NEVec::try_from_vec(errors).map_or(Ok(()), Err)?;
    Ok(Server { free, capacity, extension_changes: changes, shares })
}

pub async fn apply<'step, 'credentials>(
    address: Address<'_>,
    steps: &'step [Change],
    credential: &(dyn Fn(&str) -> Result<&'credentials SecretString, ShareFailure> + Sync),
    bound: NonZero<usize>,
) -> BTreeMap<Target<'step>, Applied<'step>> {
    async fn run<'credentials>(
        credential: &(dyn Fn(&str) -> Result<&'credentials SecretString, ShareFailure> + Sync),
        address: Address<'_>,
        connection: &mut PgConnection,
        within: &str,
        step: &Change,
    ) -> Result<(), ShareFailure> {
        let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
        let on = refused(SUPERUSER, within);
        let work_failure = |source| ShareFailure::Work { database: within.to_owned(), source };
        let statement = match step {
            Change::CreateRole { role } | Change::ResetPassword { role } | Change::EnableLogin { role } => {
                let template = match step {
                    Change::CreateRole { .. } => "SELECT format('CREATE ROLE %1$I LOGIN PASSWORD %2$L; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::text, $3::text)",
                    _ => "SELECT format('ALTER ROLE %1$I LOGIN PASSWORD %2$L VALID UNTIL ''infinity''; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::text, $3::text)",
                };
                format(template).bind(role).bind(credential(role)?.expose_secret()).bind(CLAIM)
            }
            Change::CreateDatabase { name, owner } => format("SELECT format('CREATE DATABASE %I OWNER %I', $1::text, $2::text)").bind(name).bind(owner),
            Change::Own { database, owner } => format("SELECT format('ALTER DATABASE %I OWNER TO %I', $1::text, $2::text)").bind(database).bind(owner),
            Change::Limit { role, connections } =>
                format("SELECT format('ALTER ROLE %1$I CONNECTION LIMIT %2$s; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::int, $3::text)").bind(role).bind(*connections).bind(CLAIM),
            Change::Bound { database, temp } => {
                let reader = engine_role(database, EngineRole::Reader);
                format(
                    "SELECT string_agg(\
                    format('ALTER ROLE %1$I IN DATABASE %2$I SET temp_file_limit = %3$s', account, $1::text, $3::int) || \
                    CASE WHEN EXISTS (SELECT FROM pg_db_role_setting s CROSS JOIN LATERAL unnest(s.setconfig) entry \
                         WHERE s.setdatabase = (SELECT oid FROM pg_database WHERE datname = $1) AND s.setrole = 0 \
                           AND starts_with(entry, 'idle_in_transaction_session_timeout=')) THEN '' \
                         ELSE format('; ALTER ROLE %I IN DATABASE %I SET idle_in_transaction_session_timeout = %L', account, $1::text, $2::text) END, ';') \
                    FROM unnest($4::text[]) roles(account)",
                )
                .bind(database)
                .bind(IDLE)
                .bind(*temp)
                .bind([database.clone(), reader].into_iter().bind_iter())
            }
            Change::Queue { row: super::Row { name, stream, home }, .. } => {
                let channel = if *stream { Channel::Stream } else { Channel::Queue };
                let destination = match home {
                    Home::Here { retention, senders } => Destination::Here { retention: *retention, senders: senders.iter().cloned().collect() },
                    Home::There { receiver } => Destination::Remote { receiver: receiver.clone() },
                };
                return schema::reconcile_route(connection, &Route { name: name.clone(), channel, destination }).await.map_err(work_failure);
            }
            Change::Use { role, .. } => return schema::grant_worker(connection, role).await.map_err(work_failure),
            Change::Send { database, role } => return schema::grant_sender(connection, database, role).await.map_err(work_failure),
            Change::RevokeSend { database, role } => return schema::revoke_sender(connection, database, role).await.map_err(work_failure),
            Change::Apply { .. } => return Ok(()),
            Change::Grant { database, structured } => {
                let mut transaction = connection.begin().await.map_err(&on)?;
                reconcile_grants(&mut transaction, database, &[]).await.map_err(&on)?;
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
                return transaction.commit().await.map_err(on);
            }
            Change::Retire { role } => {
                let disabled = sqlx::query_scalar("SELECT format('ALTER ROLE %I NOLOGIN PASSWORD NULL', $1::text)").bind(role);
                issued(connection, disabled).await.map_err(&on)?;
                pooler::drained(address, role).await?;
                return sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = $1").bind(role).execute(connection).await.map(drop).map_err(on);
            }
            Change::ExtensionPath { database, setting } => return configuration::extension_path(connection, database, setting.as_deref()).await,
            Change::Extensions { database, extensions } => return extensions::reconcile(connection, database, extensions).await,
            Change::Configure { database, settings } => {
                if configuration::configured(connection, database, settings).await? {
                    pooler::reconnect(address.pooler, address.password, Some(database)).await?;
                    configuration::pending(connection, database, false).await.map_err(on)?;
                }
                return Ok(());
            }
            Change::Install { database, mover: role } => {
                let password = credential(role)?;
                let grant = format("SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(role);
                issued(connection, grant).await.map_err(on)?;
                let connect_options = options(address.server, role, password, database)?.options(MAINTENANCE.iter().copied());
                let mover = opened(&connect_options, role, database).await?;
                return finish(mover, role, database, async |session| {
                    schema::install(session, []).await.map_err(|source| ShareFailure::Work { database: database.to_owned(), source })
                })
                .await;
            }
        };
        issued(connection, statement).await.map_err(on)
    }
    async fn close_session(held: Option<(&str, PgConnection)>) -> Result<(), ShareFailure> {
        match held {
            Some((database, connection)) => connection.close().await.map_err(refused(SUPERUSER, database)),
            None => Ok(()),
        }
    }
    let plans = zirbana_document::error::grouped::<_, _, Vec<_>>(steps.iter().map(|step| (step.target(), [step])));
    let (roles, databases): (Vec<_>, Vec<_>) = plans.into_iter().partition(|(target, _)| matches!(target, Target::Role(_)));
    let apply = async |operations: Vec<&'step Change>| {
        let mut completed = Vec::<&Change>::with_capacity(operations.len());
        let mut session = None::<(&str, PgConnection)>;
        for step in operations.into_iter().filter(|step| !matches!(step, Change::Apply { .. })) {
            let within = match (step, step.target()) {
                (Change::CreateDatabase { .. } | Change::Own { .. }, _) | (_, Target::Role(_)) => SUPERUSER,
                (_, Target::Database(database)) => database,
            };
            let outcome = async {
                let mut connection = match session.take() {
                    Some((name, connection)) if name == within && !matches!(completed.last().copied(), Some(Change::ExtensionPath { .. })) => connection,
                    held => {
                        close_session(held).await?;
                        address.admin(within).await?
                    }
                };
                let outcome = run(credential, address, &mut connection, within, step).await;
                session = Some((within, connection));
                outcome
            }
            .await;
            match outcome {
                Ok(()) => completed.push(step),
                Err(error) => {
                    let mut error = NEVec::new(error);
                    error.extend(close_session(session).await.err());
                    return Applied { completed, interruption: Some(Interruption::Failed { operation: step, error }) };
                }
            }
        }
        Applied { completed, interruption: close_session(session).await.err().map(Interruption::Close) }
    };
    let mut outcomes = stream::iter(roles).map(async |(role, operations)| (role, apply(operations).await)).buffer_unordered(bound.get()).collect::<BTreeMap<_, _>>().await;
    let failed_roles = outcomes
        .iter()
        .filter_map(|(target, outcome)| match (target, &outcome.interruption) {
            (Target::Role(role), Some(Interruption::Failed { operation, .. })) if !matches!(operation, Change::Retire { .. }) => Some(*role),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let databases = stream::iter(databases).map(async |(target, operations): (Target<'step>, Vec<&'step Change>)| {
        let blocked = match target {
            Target::Database(database) => {
                let prerequisites = operations.iter().filter_map(|step| match step {
                    Change::CreateDatabase { owner, .. } | Change::Own { owner, .. } => Some(owner.as_str()),
                    Change::Install { mover, .. } => Some(mover.as_str()),
                    Change::Send { role, .. } => Some(role.as_str()),
                    _ => None,
                });
                let generated = EngineRole::VARIANTS.iter().map(|&kind| engine_role(database, kind));
                iter::once(database.to_owned()).chain(generated).chain(prerequisites.map(str::to_owned)).find(|role| failed_roles.contains(role.as_str()))
            }
            Target::Role(_) => None,
        };
        let applied = match blocked {
            Some(role) => Applied { completed: Vec::new(), interruption: Some(Interruption::Blocked { role }) },
            None => apply(operations).await,
        };
        (target, applied)
    });
    outcomes.extend(databases.buffer_unordered(bound.get()).collect::<Vec<_>>().await);
    outcomes
}

pub async fn recorded_structure(address: Address<'_>, database: &str, digest: &str) -> Result<(), NEVec<ShareFailure>> {
    let on = refused(SUPERUSER, database);
    address
        .session(database, async |connection| {
            let mut transaction = connection.begin().await.map_err(&on)?;
            reconcile_grants(&mut transaction, database, &[]).await.map_err(&on)?;
            let comment = sqlx::query_scalar(
                "SELECT pg_catalog.format('COMMENT ON DATABASE %I IS %L', datname,
                    CASE WHEN pg_catalog.right(pg_catalog.shobj_description(oid, 'pg_database'), pg_catalog.length($3)) = $3 THEN $2 || $3 ELSE $2 END)
                 FROM pg_catalog.pg_database WHERE datname = $1",
            )
            .bind(database)
            .bind(format!("{CLAIM}{digest}"))
            .bind(configuration::PENDING_SETTINGS);
            issued(&mut transaction, comment).await.map_err(&on)?;
            transaction.commit().await.map_err(on)
        })
        .await
        .map_err(NEVec::new)
}

async fn grants(connection: &mut PgConnection, database: &str, transferred: &[&str]) -> Result<Vec<(i32, String)>, sqlx::Error> {
    let auxiliary = [EngineRole::Migrator, EngineRole::Mover].map(|role| engine_role(database, role));
    sqlx::query_as(include_str!("grants.sql")).bind(database).bind(engine_role(database, EngineRole::Reader)).bind(&auxiliary).bind(CLAIM).bind(transferred).fetch_all(connection).await
}

pub(super) async fn reconcile_grants(transaction: &mut Transaction<'_, Postgres>, database: &str, transferred: &[&str]) -> Result<(), sqlx::Error> {
    let mut pending = grants(transaction, database, transferred).await?;
    for phase in [0, 1, 2] {
        let (selected, remaining): (Vec<_>, Vec<_>) = pending.into_iter().partition(|(priority, _)| *priority == phase);
        pending = remaining;
        if !selected.is_empty() {
            for (_, statement) in selected {
                sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut **transaction).await?;
            }
            pending = grants(transaction, database, transferred).await?;
        }
    }
    let delegated = pending.iter().filter(|(priority, _)| *priority == 3).cloned().collect::<Vec<_>>();
    for revoke in delegated {
        if pending.contains(&revoke) {
            sqlx::raw_sql(AssertSqlSafe(revoke.1)).execute(&mut **transaction).await?;
            pending = grants(transaction, database, transferred).await?;
        }
    }
    for (_, statement) in pending {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut **transaction).await?;
    }
    Ok(())
}

pub fn mover(port: NonZero<u16>, database: &str, password: &SecretString) -> Result<zirbana_worker::postgres::maintenance::Mover, ShareFailure> {
    let role = engine_role(database, EngineRole::Mover);
    options(port, &role, password, database).map(|connection| zirbana_worker::postgres::maintenance::Mover::new(connection.options(MAINTENANCE.iter().copied())))
}

// --- [HOSTED_DATABASE] -----------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Hosted {
    options: PgConnectOptions,
    administrator: String,
    maintenance: String,
}

impl Hosted {
    pub fn new(host: &str, port: NonZero<u16>, administrator: &str, password: &SecretString, maintenance: &str) -> Result<Self, ShareFailure> {
        let options = PgConnectOptions::new_without_pgpass()
            .host(host)
            .port(port.get())
            .username(administrator)
            .password(password.expose_secret())
            .database(maintenance)
            .ssl_mode(PgSslMode::Require)
            .application_name(env!("CARGO_PKG_NAME"));
        options.get_options().is_none().then_some(()).ok_or(ShareFailure::Options)?;
        Ok(Self { options, administrator: administrator.to_owned(), maintenance: maintenance.to_owned() })
    }

    pub async fn reconcile(&self, database: &str, writer: &SecretString, reader: &SecretString) -> Result<(), ShareFailure> {
        let reading = engine_role(database, EngineRole::Reader);
        let maintenance = refused(&self.administrator, &self.maintenance);
        finish(opened(&self.options, &self.administrator, &self.maintenance).await?, &self.administrator, &self.maintenance, async |admin| {
            for (role, password) in [(database, writer), (reading.as_str(), reader)] {
                let existing: Option<(Option<String>, bool, bool)> =
                    sqlx::query_as("SELECT shobj_description(oid, 'pg_authid'), rolcanlogin, coalesce(rolvaliduntil <> 'infinity'::timestamptz, false) FROM pg_roles WHERE rolname = $1")
                        .bind(role)
                        .fetch_optional(&mut *admin)
                        .await
                        .map_err(&maintenance)?;
                match existing {
                    None => {
                        issued(
                            admin,
                            sqlx::query_scalar("SELECT format('CREATE ROLE %1$I LOGIN PASSWORD %2$L; COMMENT ON ROLE %1$I IS %3$L', $1::text, $2::text, $3::text)")
                                .bind(role)
                                .bind(password.expose_secret())
                                .bind(CLAIM),
                        )
                        .await
                        .map_err(&maintenance)?;
                    }
                    Some((mark, enabled, expiring)) if mark.as_deref() == Some(CLAIM) => {
                        let current = enabled && !expiring && self.login(&self.maintenance, role, password).await?;
                        if !current {
                            issued(
                                admin,
                                sqlx::query_scalar("SELECT format('ALTER ROLE %I LOGIN PASSWORD %L VALID UNTIL ''infinity''', $1::text, $2::text)").bind(role).bind(password.expose_secret()),
                            )
                            .await
                            .map_err(&maintenance)?;
                        }
                    }
                    Some(_) => return Err(ShareFailure::Occupied { kind: PostgresObject::Role, name: role.to_owned() }),
                }
            }
            let database_owner: Option<(String, bool)> =
                sqlx::query_as("SELECT pg_get_userbyid(datdba)::text, pg_has_role($1, 'SET') AND pg_has_role($1, 'USAGE') FROM pg_database WHERE datname = $1").bind(database).fetch_optional(&mut *admin).await.map_err(&maintenance)?;
            match database_owner {
                Some((owner, true)) if owner == database => (),
                Some((owner, false)) if owner == database => {
                    issued(admin, sqlx::query_scalar("SELECT format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', $1::text, current_user)").bind(database)).await.map_err(&maintenance)?;
                }
                Some(_) => return Err(ShareFailure::Occupied { kind: PostgresObject::Database, name: database.to_owned() }),
                None => {
                    issued(admin, sqlx::query_scalar("SELECT format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', $1::text, current_user)").bind(database)).await.map_err(&maintenance)?;
                    issued(admin, sqlx::query_scalar("SELECT format('CREATE DATABASE %1$I OWNER %1$I', $1::text)").bind(database)).await.map_err(&maintenance)?;
                }
            }
            Ok(())
        })
        .await?;
        let administrator_refused = refused(&self.administrator, database);
        let options = self.options.clone().database(database);
        finish(opened(&options, &self.administrator, database).await?, &self.administrator, database, async |connection| {
            let mut transaction = connection.begin().await.map_err(&administrator_refused)?;
            reconcile_grants(&mut transaction, database, &[]).await.map_err(&administrator_refused)?;
            transaction.commit().await.map_err(&administrator_refused)
        })
        .await?;
        for (role, password) in [(database, writer), (reading.as_str(), reader)] {
            let login = self.options.clone().database(database).username(role).password(password.expose_secret());
            opened(&login, role, database).await?.close().await.map_err(refused(role, database))?;
        }
        Ok(())
    }

    pub async fn pool_capacity(&self) -> Result<i32, ShareFailure> {
        let refused = refused(&self.administrator, &self.maintenance);
        finish(opened(&self.options, &self.administrator, &self.maintenance).await?, &self.administrator, &self.maintenance, async |connection| {
            sqlx::query_scalar(
                "SELECT current_setting('max_connections')::int - current_setting('superuser_reserved_connections')::int - coalesce(current_setting('reserved_connections', true)::int, 0) - 1",
            )
            .fetch_one(connection)
            .await
            .map_err(&refused)
        })
        .await
    }

    pub async fn pooled(&self, host: &str, port: NonZero<u16>, database: &str, role: &str, password: &SecretString) -> Result<(), ShareFailure> {
        let options = self.options.clone().host(host).port(port.get()).database(database).username(role).password(password.expose_secret()).statement_cache_capacity(0);
        opened(&options, role, database).await?.close().await.map_err(refused(role, database))
    }

    async fn login(&self, database: &str, role: &str, password: &SecretString) -> Result<bool, ShareFailure> {
        let options = self.options.clone().database(database).username(role).password(password.expose_secret());
        match PgConnection::connect_with(&options).await {
            Ok(connection) => connection.close().await.map(|()| true).map_err(refused(role, database)),
            Err(source) => match login_error(&source) {
                Some(("28P01", _)) => Ok(false),
                Some(("42501", Some("CheckMyDatabase")) | ("53300", Some("InitializeSessionUserId" | "CheckMyDatabase"))) => Ok(true),
                _ => Err(refused(role, database)(source)),
            },
        }
    }
}

pub(super) fn options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnectOptions, ShareFailure> {
    let options = PgConnectOptions::new_without_pgpass().host(&Ipv4Addr::LOCALHOST.to_string()).hostaddr(Ipv4Addr::LOCALHOST).port(port.get());
    let options = options.username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable).application_name(env!("CARGO_PKG_NAME"));
    options.get_options().is_none().then_some(options).ok_or(ShareFailure::Options)
}

async fn connected(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, ShareFailure> {
    let options = options(port, role, password, database)?;
    opened(&options, role, database).await
}

async fn opened(options: &PgConnectOptions, role: &str, database: &str) -> Result<PgConnection, ShareFailure> {
    let call = Call::Postgres { role: role.to_owned(), database: database.to_owned() };
    PgConnection::connect_with(options).await.map_err(|source| ShareFailure::Postgres { call, source: Box::new(source) })
}

async fn finish<T>(mut connection: PgConnection, role: &str, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, ShareFailure>) -> Result<T, ShareFailure> {
    let outcome = run(&mut connection).await;
    let closed = connection.close().await.map_err(refused(role, database));
    Validated::from(outcome).map2(Validated::from(closed), |value, ()| value).ok().map_err(ShareFailure::independent)
}

fn login_error(source: &sqlx::Error) -> Option<(&str, Option<&str>)> {
    source.as_database_error()?.try_downcast_ref::<PgDatabaseError>().map(|error| (error.code(), error.routine()))
}

pub(super) async fn issued(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    let written = statement.fetch_one(&mut *connection).await?;
    connection.execute(sqlx::raw_sql(AssertSqlSafe(written))).await.map(drop)
}

pub(super) fn refused(role: &str, database: &str) -> impl Fn(sqlx::Error) -> ShareFailure {
    let call = Call::Postgres { role: role.to_owned(), database: database.to_owned() };
    move |source| ShareFailure::Postgres { call: call.clone(), source: Box::new(source) }
}
