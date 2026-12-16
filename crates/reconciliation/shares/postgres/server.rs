use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use futures::future::{self, OptionFuture};
use futures::stream::{self, StreamExt as _, TryStreamExt as _};
use itertools::Itertools as _;
use jiff::SignedDuration;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret as _, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgSslMode};
use sqlx::query::{Query, QueryScalar};
use sqlx::{AssertSqlSafe, Connection as _, PgConnection, Postgres};
use validated::Validated;
use zirbana_document::postgres::{EngineRole, engine_role};
use zirbana_document::{Generated, Member, ports};

use super::{Capacity, Database, Home, IDLE, Login, Observed, Role, Row, Server, Step, Work, senders, sql};
use crate::{Call, Instance, SharesError, Wanted};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(super) const SUPERUSER: &str = "postgres";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Address<'record> {
    pub(super) server: NonZero<u16>,
    pooler: NonZero<u16>,
    pub(super) password: &'record SecretString,
}

impl<'record> Address<'record> {
    pub(super) fn new(instance: &Instance<'record>) -> Validated<Self, SharesError> {
        const PORTS: [NonZero<u16>; 2] = *ports(Member::Postgres).as_array().unwrap();
        let [served, pooled] = PORTS;
        let password = Validated::from(instance.secret(Generated::Password));
        Validated::from(instance.port(served)).map3(Validated::from(instance.port(pooled)), password, |server, pooler, secret| Self { server, pooler, password: secret })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observed(instance: &Instance<'_>, wanted: &[Wanted<'_>], bound: NonZero<usize>) -> Result<Server, NEVec<SharesError>> {
    const READ: &str = "CREATE TEMPORARY TABLE free (blocks bigint, size bigint); \
         COPY free FROM PROGRAM 'stat --file-system --format=\"%a %S\" \"$PGDATA\"' WITH (DELIMITER ' '); \
         CREATE TEMPORARY TABLE nofile (hard bigint); \
         COPY nofile FROM PROGRAM 'awk ''/^Max open files/ { print $5 }'' /proc/self/limits'";
    const CAPACITY: &str = "SELECT greatest(f.blocks * f.size, 0) AS free, n.hard AS nofile, \
         current_setting('max_connections')::int AS max_connections, \
         current_setting('superuser_reserved_connections')::int AS superuser_reserved_connections, \
         current_setting('reserved_connections')::int AS reserved_connections \
         FROM free f, nofile n";
    const ROLES: &str = "SELECT rolname::text, rolcanlogin, nullif(rolconnlimit, -1) FROM pg_roles WHERE rolname = ANY($1)";
    #[derive(sqlx::FromRow)]
    struct Measured {
        free: i64,
        nofile: i64,
        max_connections: i32,
        superuser_reserved_connections: i32,
        reserved_connections: i32,
    }
    async fn probed(address: Address<'_>, instance: &Instance<'_>, role: String, can: bool) -> Result<(String, Login), SharesError> {
        let password = instance.credentials.get(&role).and_then(|words| words.get(&Generated::Password)).copied();
        let login = match (can, password) {
            (false, _) => Ok(Login::Retired),
            (true, None) => Ok(Login::Refused),
            (true, Some(password)) => match connected(address.pooler, &role, password, SUPERUSER).await {
                Ok(probe) => probe.close().await.map(|()| Login::Passed).map_err(refused(&role, SUPERUSER)),
                Err(SharesError::Postgres { call: _, source: sqlx::Error::Database(answer) }) if answer.code().as_deref() == Some("08P01") => Ok(Login::Refused),
                Err(failed) => Err(failed),
            },
        }?;
        Ok((role, login))
    }
    async fn inside(address: Address<'_>, spelling: &str) -> Result<Database, SharesError> {
        #[derive(sqlx::FromRow)]
        #[expect(clippy::struct_excessive_bools, reason = "A row of `pg_database` holds one column per fact the planner reads, each of them a test")]
        struct Seen {
            owner: String,
            comment: Option<String>,
            public: bool,
            connects: bool,
            temp: Option<i32>,
            idled: bool,
            related: bool,
            extensions: Vec<String>,
            defaulted: bool,
            installed: bool,
        }
        #[derive(sqlx::FromRow)]
        struct Schema {
            version: i64,
            used: bool,
            granted: Vec<String>,
        }
        #[derive(sqlx::FromRow)]
        struct Queued {
            name: String,
            stream: bool,
            receiver: Option<String>,
            retention: i64,
            senders: Vec<String>,
        }
        const DATABASE: &str = "WITH runtime AS (SELECT r.oid FROM pg_roles r WHERE r.rolname = current_database()), \
             acl AS (SELECT d.defaclobjtype::text AS kind, a.grantee, a.privilege_type FROM pg_default_acl d CROSS JOIN LATERAL aclexplode(d.defaclacl) a \
             WHERE d.defaclrole = (SELECT oid FROM pg_roles WHERE rolname = $1) AND d.defaclnamespace = 0), \
             wanted (kind, privilege) AS (VALUES ('r', 'SELECT'), ('r', 'INSERT'), ('r', 'UPDATE'), ('r', 'DELETE'), ('S', 'USAGE'), ('S', 'SELECT'), ('f', 'EXECUTE')) \
             SELECT pg_get_userbyid(d.datdba)::text AS owner, shobj_description(d.oid, 'pg_database') AS comment, \
             has_database_privilege('public', d.oid, 'CONNECT') OR has_database_privilege('public', d.oid, 'TEMPORARY') AS public, \
             coalesce((SELECT has_database_privilege(r.oid, d.oid, 'CONNECT') AND has_database_privilege(r.oid, d.oid, 'TEMPORARY') FROM runtime r), false) AS connects, \
             (SELECT substring(c FROM '^temp_file_limit=([0-9]+)$')::int FROM pg_db_role_setting s, unnest(s.setconfig) c \
             WHERE s.setdatabase = d.oid AND s.setrole = (SELECT oid FROM runtime) AND c ~ '^temp_file_limit=[0-9]+$') AS temp, \
             coalesce((SELECT $2 = ANY(s.setconfig) FROM pg_db_role_setting s WHERE s.setdatabase = d.oid AND s.setrole = (SELECT oid FROM runtime)), false) AS idled, \
             EXISTS (SELECT FROM pg_class c JOIN pg_namespace s ON s.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
             AND c.relpersistence <> 't' AND s.nspname NOT IN ('pg_catalog', 'information_schema', 'zirbana') \
             AND NOT EXISTS (SELECT FROM pg_depend e WHERE e.classid = 'pg_class'::regclass AND e.objid = c.oid AND e.deptype = 'e')) AS related, \
             ARRAY(SELECT extname::text FROM pg_extension) AS extensions, \
             NOT EXISTS (SELECT kind, privilege FROM wanted EXCEPT SELECT kind, privilege_type FROM acl WHERE grantee = (SELECT oid FROM runtime)) \
             AND NOT EXISTS (SELECT FROM acl WHERE grantee = 0 AND kind = 'f') AS defaulted, \
             to_regclass('zirbana.migrations') IS NOT NULL AS installed \
             FROM pg_database d WHERE d.datname = current_database()";
        const USED: &str = "SELECT coalesce((SELECT max(version) FROM zirbana.migrations WHERE success), 0) AS version, \
             coalesce((SELECT has_schema_privilege(r.oid, 'zirbana', 'USAGE') \
             AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
             AND NOT has_table_privilege(r.oid, c.oid, 'SELECT, INSERT, UPDATE, DELETE')) \
             AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND CASE WHEN c.relkind = 'S' THEN NOT has_sequence_privilege(r.oid, c.oid, 'USAGE, SELECT') END) \
             AND NOT EXISTS (SELECT FROM pg_proc f WHERE f.pronamespace = 'zirbana'::regnamespace AND NOT has_function_privilege(r.oid, f.oid, 'EXECUTE')) \
             FROM pg_roles r WHERE r.rolname = current_database()), false) AS used, \
             ARRAY(SELECT r.rolname::text FROM pg_roles r WHERE NOT r.rolsuper AND has_database_privilege(r.oid, current_database(), 'CONNECT') \
             AND has_schema_privilege(r.oid, 'zirbana', 'USAGE') AND has_function_privilege(r.oid, to_regproc('zirbana.send'), 'EXECUTE') \
             AND has_function_privilege(r.oid, to_regproc('zirbana.emit'), 'EXECUTE') \
             AND has_function_privilege(r.oid, to_regproc('zirbana.version'), 'EXECUTE')) AS granted";
        const ROWS: &str = "SELECT name, stream, receiver, (extract(epoch FROM retention) * 1000000)::bigint AS retention, senders FROM zirbana.queue";
        let within = refused(SUPERUSER, spelling);
        let mut connection = connected(address.server, SUPERUSER, address.password, spelling).await?;
        let idle = format!("idle_in_transaction_session_timeout={IDLE}");
        let query = sqlx::query_as::<_, Seen>(DATABASE).bind(engine_role(spelling, EngineRole::Migrator)).bind(idle);
        let Seen { owner, comment, public, connects, temp, idled, related, extensions, defaulted, installed } = query.fetch_one(&mut connection).await.map_err(&within)?;
        let work = if installed {
            let Schema { version, used, granted } = sqlx::query_as::<_, Schema>(USED).fetch_one(&mut connection).await.map_err(&within)?;
            (version <= zirbana_worker::version()).ok_or_else(|| SharesError::Version { database: spelling.to_owned(), installed: version })?;
            let rows = sqlx::query_as::<_, Queued>(ROWS).fetch_all(&mut connection).await.map_err(&within)?;
            let rows = rows.into_iter().map(|Queued { name, stream, receiver, retention: micros, senders }| {
                let retention = SignedDuration::from_micros(micros);
                let home = match receiver {
                    Some(app) => Home::There { receiver: app },
                    None => Home::Here { retention, senders: senders.into_iter().collect() },
                };
                Row { name, stream, home }
            });
            Some(Work { current: version == zirbana_worker::version(), rows: rows.collect(), used, senders: granted.into_iter().collect() })
        } else {
            None
        };
        connection.close().await.map_err(within)?;
        Ok(Database { owner, comment, related, extensions: extensions.into_iter().collect(), public, granted: connects && defaulted, temp: temp.filter(|_| idled), work })
    }
    async fn shared(address: Address<'_>, instance: &Instance<'_>, name: &str, roles: Vec<(String, bool, Option<i32>)>, exists: bool) -> Validated<(String, Observed), SharesError> {
        let probes = roles.into_iter().map(async |(role, can, connections)| probed(address, instance, role, can).await.map(|(named, login)| (named, Role { login, connections })));
        let logins = future::join_all(probes);
        let database = OptionFuture::from(exists.then(|| inside(address, name)));
        let (logins, database) = future::join(logins, database).await;
        let logins = logins.into_iter().collect::<Validated<BTreeMap<_, _>, _>>();
        logins.map2(Validated::from(database.transpose()), |seen, held| (name.to_owned(), Observed { roles: seen, database: held }))
    }
    let address = Address::new(instance).ok()?;
    let asked = wanted.iter().map(|share| share.spelling).collect::<BTreeSet<_>>();
    let admitted = &wanted.iter().flat_map(|share| senders(share.work)).collect::<BTreeSet<_>>() - &asked;
    let spellings = instance.spellings(wanted);
    let movers = spellings.iter().map(|spelling| engine_role(spelling, EngineRole::Mover)).collect::<BTreeSet<_>>();
    let databases = spellings.iter().copied().filter(|spelling| !movers.contains(*spelling) && !admitted.contains(spelling)).collect::<Vec<_>>();
    let owned = databases.iter().map(|&database| (database, vec![database.to_owned(), engine_role(database, EngineRole::Migrator), engine_role(database, EngineRole::Mover)]));
    let entries = iter::chain(owned, admitted.iter().map(|&sender| (sender, vec![sender.to_owned()]))).collect::<Vec<_>>();
    let names = entries.iter().flat_map(|(_, roles)| roles).map(String::as_str).collect::<Vec<_>>();
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = connected(address.server, SUPERUSER, address.password, SUPERUSER).await?;
    sqlx::raw_sql(READ).execute(&mut admin).await.map_err(&administered)?;
    let measured = sqlx::query_as::<_, Measured>(CAPACITY).fetch_one(&mut admin).await.map_err(&administered)?;
    let Measured { free, nofile, max_connections, superuser_reserved_connections, reserved_connections } = measured;
    let capacity = Capacity {
        max_connections: max_connections.cast_unsigned(),
        superuser_reserved_connections: superuser_reserved_connections.cast_unsigned(),
        reserved_connections: reserved_connections.cast_unsigned(),
        nofile: nofile.cast_unsigned(),
    };
    let held = sqlx::query_as::<_, (String, bool, Option<i32>)>(ROLES).bind(&names).fetch_all(&mut admin).await.map_err(&administered)?;
    let existing = sqlx::query_scalar::<_, String>("SELECT datname::text FROM pg_database WHERE datname = ANY($1)").bind(&databases).fetch_all(&mut admin).await.map_err(&administered)?;
    admin.close().await.map_err(administered)?;
    let held = held.into_iter().map(|(role, can, connections)| (role, (can, connections))).collect::<BTreeMap<_, _>>();
    let existing = existing.into_iter().collect::<BTreeSet<_>>();
    let entries = entries.into_iter().map(|(name, roles)| {
        let found = roles.into_iter().filter_map(|role| held.get(&role).copied().map(move |(can, connections)| (role, can, connections)));
        (name, found.collect::<Vec<_>>(), existing.contains(name))
    });
    let shares = stream::iter(entries).map(|(name, roles, exists)| shared(address, instance, name, roles, exists)).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    let shares = shares.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?;
    Ok(Server { free: free.cast_unsigned(), capacity, shares })
}

pub async fn carried(instance: &Instance<'_>, steps: &[Step]) -> Result<(), NEVec<SharesError>> {
    enum Session<'step> {
        Admin { database: &'step str, statements: Vec<QueryScalar<'step, Postgres, String, PgArguments>> },
        Row { database: &'step str, statement: Query<'step, Postgres, PgArguments> },
        Migrator { database: &'step str, role: String, password: &'step SecretString, texts: Vec<String>, comment: QueryScalar<'step, Postgres, String, PgArguments> },
        Install { database: &'step str, role: &'step str, password: &'step SecretString, grant: QueryScalar<'step, Postgres, String, PgArguments> },
    }
    fn session<'step>(instance: &Instance<'step>, step: &'step Step) -> Validated<Session<'step>, SharesError> {
        let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
        let kept = |role: &str| Validated::from(instance.kept(role, Generated::Password));
        let admin = |database: &'step str, statements| Validated::Good(Session::Admin { database, statements });
        let login = |template: &'static str, role: &'step String| {
            kept(role).map(move |password| Session::Admin { database: SUPERUSER, statements: vec![format(template).bind(role).bind(password.expose_secret())] })
        };
        match step {
            Step::CreateRole { role } => login("SELECT format('CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text)", role),
            Step::ResetPassword { role } | Step::EnableLogin { role } => login("SELECT format('ALTER ROLE %I LOGIN PASSWORD %L', $1::text, $2::text)", role),
            Step::Retire { role } => admin(SUPERUSER, vec![format("SELECT format('ALTER ROLE %I NOLOGIN', $1::text)").bind(role)]),
            Step::CreateDatabase { name, owner } => admin(SUPERUSER, vec![format("SELECT format('CREATE DATABASE %I OWNER %I', $1::text, $2::text)").bind(name).bind(owner)]),
            Step::Own { database, owner } => admin(SUPERUSER, vec![format("SELECT format('ALTER DATABASE %I OWNER TO %I', $1::text, $2::text)").bind(database).bind(owner)]),
            Step::Limit { role, connections } => admin(SUPERUSER, vec![format("SELECT format('ALTER ROLE %I CONNECTION LIMIT %s', $1::text, $2::int)").bind(role).bind(*connections)]),
            Step::Bound { database, temp } => admin(
                SUPERUSER,
                vec![
                    format("SELECT format('ALTER ROLE %1$I IN DATABASE %1$I SET idle_in_transaction_session_timeout = %2$L', $1::text, $2::text)").bind(database).bind(IDLE),
                    format("SELECT format('ALTER ROLE %1$I IN DATABASE %1$I SET temp_file_limit = %2$s', $1::text, $2::int)").bind(database).bind(*temp),
                ],
            ),
            Step::Grant { database, structured } => {
                let runtime = [
                    "SELECT format('GRANT CONNECT, TEMPORARY ON DATABASE %2$I TO %2$I', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO %I', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT USAGE, SELECT ON SEQUENCES TO %I', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT EXECUTE ON FUNCTIONS TO %I', $1::text, $2::text)",
                ];
                let owner = structured.then(|| engine_role(database, EngineRole::Migrator));
                let runtime = owner.into_iter().flat_map(|owner| runtime.map(move |template| format(template).bind(owner.clone()).bind(database)));
                admin(database, iter::chain([format("SELECT format('REVOKE ALL ON DATABASE %I FROM PUBLIC', $1::text)").bind(database)], runtime).collect())
            }
            Step::CreateExtension { database, name } => admin(database, vec![format("SELECT format('CREATE EXTENSION IF NOT EXISTS %I', $1::text)").bind(<&'static str>::from(*name))]),
            Step::Install { database, mover: role } => {
                let grant = format("SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(role);
                kept(role).map(|password| Session::Install { database, role, password, grant })
            }
            Step::Queue { database, row: Row { name, stream, home: Home::Here { retention, senders } } } => {
                const HOME: &str = "SELECT zirbana.home($1, $2, $3, $4)";
                let senders = senders.iter().map(String::as_str).collect::<Vec<_>>();
                let homed = sqlx::query::<Postgres>(HOME).bind(name).bind(*stream).bind(retention.unsigned_abs()).bind(senders);
                Validated::Good(Session::Row { database, statement: homed })
            }
            Step::Queue { database, row: Row { name, stream, home: Home::There { receiver } } } => {
                let sent = "INSERT INTO zirbana.queue (name, stream, receiver) VALUES ($1, $2, $3) \
                     ON CONFLICT (name) DO UPDATE SET stream = excluded.stream, receiver = excluded.receiver";
                Validated::Good(Session::Row { database, statement: sqlx::query::<Postgres>(sent).bind(name).bind(*stream).bind(receiver) })
            }
            Step::Use { database, role } => {
                let used = [
                    "SELECT format('GRANT USAGE ON SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA zirbana TO %I', $1::text)",
                ];
                admin(database, used.into_iter().map(|template| format(template).bind(role)).collect())
            }
            Step::Send { database, role } => admin(
                database,
                vec![
                    format("SELECT format('GRANT CONNECT ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(role),
                    format("SELECT format('GRANT USAGE ON SCHEMA zirbana TO %I', $1::text)").bind(role),
                    format("SELECT format('GRANT EXECUTE ON FUNCTION zirbana.send, zirbana.emit, zirbana.version TO %I', $1::text)").bind(role),
                ],
            ),
            Step::Apply { database, files, hash } => {
                let role = engine_role(database, EngineRole::Migrator);
                let texts = files.iter().map(|(file, bytes)| String::from_utf8(bytes.clone()).map_err(|source| SharesError::Text { file: file.clone(), source }));
                let comment = format("SELECT format('COMMENT ON DATABASE %I IS %L', $1::text, $2::text)").bind(database).bind(hash);
                kept(&role).map2(texts.collect::<Validated<Vec<_>, _>>(), |password, read| Session::Migrator { database, role, password, texts: read, comment })
            }
        }
    }
    async fn run(address: Address<'_>, session: Session<'_>) -> Result<(), SharesError> {
        match session {
            Session::Admin { database, statements } => administered(address, database, statements).await,
            Session::Row { database, statement } => {
                let on = refused(SUPERUSER, database);
                let mut connection = connected(address.server, SUPERUSER, address.password, database).await?;
                statement.execute(&mut connection).await.map_err(&on)?;
                connection.close().await.map_err(on)
            }
            Session::Migrator { database, role, password, texts, comment } => {
                let on = refused(&role, database);
                let mut connection = connected(address.server, &role, password, database).await?;
                let transaction = connection.begin().await.map_err(&on)?;
                let mut transaction = stream::iter(texts)
                    .map(Ok)
                    .try_fold(transaction, async |mut held, text| {
                        sqlx::raw_sql(AssertSqlSafe(text)).execute(&mut *held).await?;
                        Ok(held)
                    })
                    .await
                    .map_err(&on)?;
                issued(&mut transaction, comment).await.map_err(&on)?;
                transaction.commit().await.map_err(&on)?;
                connection.close().await.map_err(on)
            }
            Session::Install { database, role, password, grant } => {
                administered(address, database, vec![grant]).await?;
                let on = refused(role, database);
                let mut connection = connected(address.server, role, password, database).await?;
                zirbana_worker::install(&mut connection, []).await.map_err(|source| SharesError::Work { database: database.to_owned(), source })?;
                connection.close().await.map_err(on)
            }
        }
    }
    let sessions = steps.iter().map(|step| session(instance, step)).collect::<Validated<Vec<_>, _>>();
    let (address, sessions) = Address::new(instance).map2(sessions, |found, built| (found, built)).ok()?;
    stream::iter(sessions).map(Ok).try_for_each(|each| run(address, each)).await.map_err(NEVec::new)
}

pub async fn read(folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, SharesError> {
    let root = folder.to_owned();
    let walked = move || {
        let depth = root.components().count();
        let entries = ignore::WalkBuilder::new(&root).standard_filters(false).follow_links(true).build();
        let entries = entries.map(move |entry| match entry {
            Ok(found) => Ok(found),
            Err(source) => Err(SharesError::Folder { folder: root.clone(), source }),
        });
        let files = entries.filter_ok(|found| found.file_type().is_some_and(|kind| !kind.is_dir()) && sql(found.path()));
        let contents = files.map(move |found| found.and_then(move |file| Ok((file.path().components().skip(depth).collect::<PathBuf>(), fs_err::read(file.path())?))));
        contents.collect::<Result<BTreeMap<_, _>, SharesError>>()
    };
    tokio::task::spawn_blocking(walked).await.map_err(io::Error::from)?
}

pub(super) async fn connected(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, SharesError> {
    let options = PgConnectOptions::new_without_pgpass().host(&Ipv4Addr::LOCALHOST.to_string()).hostaddr(Ipv4Addr::LOCALHOST).port(port.get());
    let options = options.username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable).application_name(env!("CARGO_PKG_NAME"));
    options.get_options().is_none().ok_or(SharesError::Options)?;
    let call = Call::Postgres { role: role.to_owned(), database: database.to_owned() };
    PgConnection::connect_with(&options).await.map_err(|source| SharesError::Postgres { call, source: Box::new(source) })
}

pub(super) async fn administered(address: Address<'_>, database: &str, statements: Vec<QueryScalar<'_, Postgres, String, PgArguments>>) -> Result<(), SharesError> {
    let on = refused(SUPERUSER, database);
    let connection = connected(address.server, SUPERUSER, address.password, database).await?;
    let connection = stream::iter(statements)
        .map(Ok)
        .try_fold(connection, async |mut held, statement| {
            issued(&mut held, statement).await?;
            Ok(held)
        })
        .await
        .map_err(&on)?;
    connection.close().await.map_err(on)
}

async fn issued(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    let written = statement.fetch_one(&mut *connection).await?;
    sqlx::raw_sql(AssertSqlSafe(written)).execute(connection).await.map(drop)
}

pub(super) fn refused(role: &str, database: &str) -> impl Fn(sqlx::Error) -> SharesError {
    let call = Call::Postgres { role: role.to_owned(), database: database.to_owned() };
    move |source| SharesError::Postgres { call: call.clone(), source: Box::new(source) }
}
