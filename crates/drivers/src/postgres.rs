//! The database shares of a PostgreSQL instance through `sqlx` at its loopback ports.
//!
//! Each share is observed as the planner reads it, each step of a plan carried out as `postgres` or as a share's migrator, and a share's folder
//! read from this computer (decisions 275, 277, 329, 330, 337, 461, 462, 546, and 566).

use core::iter;
use core::net::Ipv4Addr;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use jiff::SignedDuration;
use secrecy::{ExposeSecret as _, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgSslMode};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection as _, PgConnection, Postgres};
use zirbana_planner::share::{Bound, Database, Home, IDLE, Login, Observed, Row, Server, Step, Work};

use crate::procedure::ShareError;

/// A PostgreSQL instance as this computer reaches it: its server's and its pooler's loopback ports, and its superuser's password.
#[derive(Debug, Clone, Copy)]
pub struct Address<'address> {
    pub server: u16,
    pub pooler: u16,
    pub password: &'address SecretString,
}

/// The superuser every step runs as but a folder's.
const SUPERUSER: &str = "postgres";

/// The refusal of a statement or a login of `role` on `database`.
fn refused(role: &str, database: &str) -> impl Fn(sqlx::Error) -> ShareError {
    let (role, database) = (role.to_owned(), database.to_owned());
    move |source| ShareError::Postgres { role: role.clone(), database: database.clone(), source }
}

/// A session at `127.0.0.1:<port>` as `role`, opened from the options decision 546 sets alone, `PGOPTIONS` refused.
async fn session(port: u16, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, ShareError> {
    let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").hostaddr(Ipv4Addr::LOCALHOST).port(port).username(role).password(password.expose_secret());
    options.get_options().map_or(Ok(()), |_| Err(ShareError::Options))?;
    PgConnection::connect_with(&options.database(database).ssl_mode(PgSslMode::Disable)).await.map_err(refused(role, database))
}

/// The free volume of the server and each share's roles and database by spelling.
///
/// `postgres` reads them at the server's port, the free bytes of the volume of `$PGDATA` by `stat` run through `COPY FROM PROGRAM`, which only
/// the superuser may, and each role that can log in meets `PgBouncer`'s `auth_query` at the pooler's port, with its record's password, to
/// database `postgres` (decision 461). A relation is one no extension made, a table, view, or sequence of a schema not the server's own outside
/// a session's temporary schema, so an extension's own tables leave a failed folder's database fresh (decision 462).
pub async fn observed(address: &Address<'_>, spellings: impl IntoIterator<Item = &str>, passwords: &BTreeMap<String, SecretString>) -> Result<Server, ShareError> {
    /// The work schema of the database `inside` is connected to, the database of the runtime role `database`'s name, as `Work` holds it, refused
    /// where it holds another version than the engine's, which no step of this release changes.
    async fn worked(inside: &mut PgConnection, database: &str) -> Result<Work, ShareError> {
        /// Inside a database holding the work schema: its version, whether the runtime role `$1` holds every right of `Step::Use` on it, a partition
        /// of the mover's own read through its parent, and each role but a superuser holding what `Step::Send` grants.
        const WORK: &str = "SELECT (SELECT version FROM zirbana.self), \
             coalesce((SELECT has_schema_privilege(r.oid, 'zirbana', 'USAGE') \
             AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
             AND NOT has_table_privilege(r.oid, c.oid, 'SELECT, INSERT, UPDATE, DELETE')) \
             AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND CASE WHEN c.relkind = 'S' THEN NOT has_sequence_privilege(r.oid, c.oid, 'USAGE, SELECT') END) \
             AND NOT EXISTS (SELECT FROM pg_proc f WHERE f.pronamespace = 'zirbana'::regnamespace AND NOT has_function_privilege(r.oid, f.oid, 'EXECUTE')) \
             FROM pg_roles r WHERE r.rolname = $1), false), \
             ARRAY(SELECT r.rolname::text FROM pg_roles r WHERE NOT r.rolsuper AND has_database_privilege(r.oid, current_database(), 'CONNECT') \
             AND has_schema_privilege(r.oid, 'zirbana', 'USAGE') AND has_function_privilege(r.oid, to_regproc('zirbana.send'), 'EXECUTE') \
             AND has_function_privilege(r.oid, to_regproc('zirbana.emit'), 'EXECUTE'))";
        /// Each row of `zirbana.queue`, its retention in microseconds.
        const ROWS: &str = "SELECT name, home, stream, coalesce(receiver, ''), (extract(epoch FROM retention) * 1000000)::bigint FROM zirbana.queue";
        let within = refused(SUPERUSER, database);
        let (version, used, senders) = sqlx::query_as::<_, (i32, bool, Vec<String>)>(WORK).bind(database).fetch_one(&mut *inside).await.map_err(&within)?;
        (version == zirbana_catalog::WORK_VERSION).ok_or_else(|| ShareError::Version { database: database.to_owned(), installed: version })?;
        let rows = sqlx::query_as::<_, (String, bool, bool, String, i64)>(ROWS).fetch_all(&mut *inside).await.map_err(within)?;
        let rows =
            rows.into_iter().map(|(name, home, stream, receiver, micros)| Row { name, stream, home: if home { Home::Here(SignedDuration::from_micros(micros)) } else { Home::There { receiver } } });
        Ok(Work { rows: rows.collect(), used, senders: senders.into_iter().collect() })
    }
    /// The blocks of the volume of the server's data free to it and their size, in a table of the session.
    const FREE: &str = "CREATE TEMPORARY TABLE free (blocks bigint, size bigint); \
         COPY free FROM PROGRAM 'stat --file-system --format=\"%a %S\" \"$PGDATA\"' WITH (DELIMITER ' ')";
    /// A database's owner, its comment, whether `PUBLIC` holds `CONNECT` or `TEMPORARY` on it, whether the role of its name holds both, that
    /// role's `CONNECTION LIMIT` where it holds one, and the `temp_file_limit` the database sets it, and whether it sets it the setting `$2`.
    const DATABASE: &str = "WITH runtime AS (SELECT r.oid, nullif(r.rolconnlimit, -1) AS limited FROM pg_roles r WHERE r.rolname = $1), \
         settings AS (SELECT s.setconfig FROM pg_db_role_setting s JOIN pg_database d ON d.oid = s.setdatabase WHERE d.datname = $1 AND s.setrole = (SELECT oid FROM runtime)) \
         SELECT pg_get_userbyid(d.datdba)::text, shobj_description(d.oid, 'pg_database'), \
         has_database_privilege('public', d.oid, 'CONNECT') OR has_database_privilege('public', d.oid, 'TEMPORARY'), \
         coalesce((SELECT has_database_privilege(r.oid, d.oid, 'CONNECT') AND has_database_privilege(r.oid, d.oid, 'TEMPORARY') FROM runtime r), false), \
         (SELECT limited FROM runtime), \
         (SELECT substring(c FROM '^temp_file_limit=([0-9]+)$')::int FROM settings, unnest(settings.setconfig) c WHERE c ~ '^temp_file_limit=[0-9]+$'), \
         coalesce((SELECT $2 = ANY(setconfig) FROM settings), false) \
         FROM pg_database d WHERE d.datname = $1";
    /// Inside a database: whether a relation no extension made sits in its schemas but the work schema, its extensions, and whether the default privileges of the
    /// migrator `$1` grant the runtime role `$2` what decision 330 states and leave `PUBLIC` no `EXECUTE`.
    const INSIDE: &str = "WITH acl AS (SELECT d.defaclobjtype::text AS kind, a.grantee, a.privilege_type FROM pg_default_acl d CROSS JOIN LATERAL aclexplode(d.defaclacl) a \
         WHERE d.defaclrole = (SELECT oid FROM pg_roles WHERE rolname = $1) AND d.defaclnamespace = 0) \
         SELECT EXISTS (SELECT FROM pg_class c JOIN pg_namespace s ON s.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
         AND c.relpersistence <> 't' AND s.nspname NOT IN ('pg_catalog', 'information_schema', 'zirbana') \
         AND NOT EXISTS (SELECT FROM pg_depend e WHERE e.classid = 'pg_class'::regclass AND e.objid = c.oid AND e.deptype = 'e')), \
         ARRAY(SELECT extname::text FROM pg_extension), \
         (SELECT count(*) = 7 FROM acl WHERE grantee = (SELECT oid FROM pg_roles WHERE rolname = $2) AND (kind, privilege_type) IN \
         (('r', 'SELECT'), ('r', 'INSERT'), ('r', 'UPDATE'), ('r', 'DELETE'), ('S', 'USAGE'), ('S', 'SELECT'), ('f', 'EXECUTE'))) \
         AND NOT EXISTS (SELECT FROM acl WHERE grantee = 0 AND kind = 'f')";
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = session(address.server, SUPERUSER, address.password, SUPERUSER).await?;
    sqlx::raw_sql(FREE).execute(&mut admin).await.map_err(&administered)?;
    let free = sqlx::query_scalar::<_, i64>("SELECT greatest(blocks * size, 0) FROM free").fetch_one(&mut admin).await.map_err(&administered)?.cast_unsigned();
    let idle = format!("idle_in_transaction_session_timeout={IDLE}");
    let mut shares = BTreeMap::new();
    for spelling in spellings {
        let roles = [spelling.to_owned(), zirbana_planner::share::migrator(spelling), zirbana_planner::share::mover(spelling)];
        let held =
            sqlx::query_as::<_, (String, bool)>("SELECT rolname::text, rolcanlogin FROM pg_roles WHERE rolname = ANY($1)").bind(&roles[..]).fetch_all(&mut admin).await.map_err(&administered)?;
        let mut logins = BTreeMap::new();
        for (role, can) in held {
            let login = match (can, passwords.get(&role)) {
                (false, _) => Login::Retired,
                (true, None) => Login::Refused,
                (true, Some(password)) => match session(address.pooler, &role, password, SUPERUSER).await {
                    Ok(probe) => probe.close().await.map(|()| Login::Passed).map_err(refused(&role, SUPERUSER))?,
                    // `PgBouncer` answers a wrong password and a role its `auth_query` finds none of alike with `08P01` (decision 461).
                    Err(ShareError::Postgres { role: _, database: _, source: sqlx::Error::Database(answer) }) if answer.code().is_some_and(|code| code == "08P01") => Login::Refused,
                    Err(
                        failed @ (ShareError::Options
                        | ShareError::Unkept { .. }
                        | ShareError::Unreached { .. }
                        | ShareError::Keyless { .. }
                        | ShareError::Unported { .. }
                        | ShareError::Unshared { .. }
                        | ShareError::Refused(_)
                        | ShareError::Postgres { .. }
                        | ShareError::Text { .. }
                        | ShareError::Folder { .. }
                        | ShareError::Version { .. }
                        | ShareError::Valkey { .. }
                        | ShareError::Bucket { .. }
                        | ShareError::Sent { .. }
                        | ShareError::Read { .. }
                        | ShareError::Answered { .. }
                        | ShareError::Reply { .. }
                        | ShareError::Policy { .. }
                        | ShareError::Endpoint(_)
                        | ShareError::Request(_)
                        | ShareError::File(_)),
                    ) => {
                        return Err(failed);
                    }
                },
            };
            logins.insert(role, login);
        }
        let row = sqlx::query_as::<_, (String, Option<String>, bool, bool, Option<i32>, Option<i32>, bool)>(DATABASE).bind(spelling).bind(&idle);
        let database = match row.fetch_optional(&mut admin).await.map_err(&administered)? {
            None => None,
            Some((owner, comment, public, connects, connections, temp, idled)) => {
                let (mut inside, within) = (session(address.server, SUPERUSER, address.password, spelling).await?, refused(SUPERUSER, spelling));
                let (related, extensions, defaulted) = sqlx::query_as::<_, (bool, Vec<String>, bool)>(INSIDE).bind(&roles[1]).bind(spelling).fetch_one(&mut inside).await.map_err(&within)?;
                let installed = sqlx::query_scalar::<_, bool>("SELECT to_regclass('zirbana.self') IS NOT NULL").fetch_one(&mut inside).await.map_err(&within)?;
                let work = if installed { Some(worked(&mut inside, spelling).await?) } else { None };
                inside.close().await.map_err(within)?;
                let bound = connections.zip(temp).filter(|_| idled).map(|(connections, temp)| Bound { connections, temp });
                Some(Database { owner, comment, related, extensions: extensions.into_iter().collect(), public, granted: connects && defaulted, bound, work })
            }
        };
        shares.insert(spelling.to_owned(), Observed { roles: logins, database });
    }
    admin.close().await.map_err(administered)?;
    Ok(Server { free, shares })
}

/// Carries out each step of a plan in its order.
///
/// Each runs in a session of its own as `postgres` at the server's port, connected to the share's database for what acts inside it, and a
/// folder as its migrator in one transaction ending with its comment, each role's password its record's (decisions 277, 329, 330, 461, 462,
/// and 551). A database's grants run inside it, `PUBLIC` holding nothing on it, and where its owner is its migrator, which no name but its
/// runtime role's own, `CONNECT` and `TEMPORARY` for the runtime role of its name and the migrator's default privileges of decision 330. A
/// bound sets the runtime role's `CONNECTION LIMIT`, and in its database its `idle_in_transaction_session_timeout` and its `temp_file_limit`,
/// which only a superuser sets, so the role cannot lift it (decision 566).
pub async fn created(address: &Address<'_>, steps: &[Step], passwords: &BTreeMap<String, SecretString>) -> Result<(), ShareError> {
    /// Runs the work schema's SQL as `mover` where `database` holds none, in one transaction under the lock the worker's own `install` takes, and
    /// leaves `PUBLIC` no `EXECUTE` of its functions, so each role reaches them by its own grant alone (decisions 283 and 560).
    async fn installed(port: u16, database: &str, mover: &str, password: &SecretString) -> Result<(), ShareError> {
        let (mut connection, on) = (session(port, mover, password, database).await?, refused(mover, database));
        let mut transaction = connection.begin().await.map_err(&on)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('zirbana.install', 0))").execute(&mut *transaction).await.map_err(&on)?;
        let present = sqlx::query_scalar::<_, bool>("SELECT to_regclass('zirbana.self') IS NOT NULL").fetch_one(&mut *transaction).await.map_err(&on)?;
        if !present {
            sqlx::raw_sql(zirbana_catalog::WORK).execute(&mut *transaction).await.map_err(&on)?;
            sqlx::raw_sql("REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA zirbana FROM PUBLIC").execute(&mut *transaction).await.map_err(&on)?;
        }
        transaction.commit().await.map_err(&on)?;
        connection.close().await.map_err(on)
    }
    let kept = |role: &str| passwords.get(role).ok_or_else(|| ShareError::Unkept { name: role.to_owned() });
    // The statement the server's `format` writes of a template over its values, each identifier through `%I`, each literal through `%L`, and
    // each number through `%s` of an `int` (ledger row 43 of `STANDARD.md` section 03).
    let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
    let issued = async |connection: &mut PgConnection, written: QueryScalar<'_, Postgres, String, PgArguments>| {
        let statement = written.fetch_one(&mut *connection).await?;
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(|_| ())
    };
    for step in steps {
        let (statements, database, files): (Vec<_>, &str, Option<&[(PathBuf, Vec<u8>)]>) = match step {
            Step::CreateRole { role } => (vec![format("SELECT format('CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text)").bind(role).bind(kept(role)?.expose_secret())], SUPERUSER, None),
            Step::ResetPassword { role } => (vec![format("SELECT format('ALTER ROLE %I PASSWORD %L', $1::text, $2::text)").bind(role).bind(kept(role)?.expose_secret())], SUPERUSER, None),
            Step::EnableLogin { role } => (vec![format("SELECT format('ALTER ROLE %I LOGIN PASSWORD %L', $1::text, $2::text)").bind(role).bind(kept(role)?.expose_secret())], SUPERUSER, None),
            Step::Retire { role } => (vec![format("SELECT format('ALTER ROLE %I NOLOGIN', $1::text)").bind(role)], SUPERUSER, None),
            Step::CreateDatabase { name, owner } => (vec![format("SELECT format('CREATE DATABASE %I OWNER %I', $1::text, $2::text)").bind(name).bind(owner)], SUPERUSER, None),
            Step::Own { database, owner } => (vec![format("SELECT format('ALTER DATABASE %I OWNER TO %I', $1::text, $2::text)").bind(database).bind(owner)], SUPERUSER, None),
            Step::Bound { database, bound: Bound { connections, temp } } => {
                let bounded = [
                    format("SELECT format('ALTER ROLE %I CONNECTION LIMIT %s', $1::text, $2::int)").bind(database).bind(*connections),
                    format("SELECT format('ALTER ROLE %1$I IN DATABASE %1$I SET idle_in_transaction_session_timeout = %2$L', $1::text, $2::text)").bind(database).bind(IDLE),
                    format("SELECT format('ALTER ROLE %1$I IN DATABASE %1$I SET temp_file_limit = %2$s', $1::text, $2::int)").bind(database).bind(*temp),
                ];
                (bounded.into(), SUPERUSER, None)
            }
            Step::Grant { database, owner } => {
                let revoked = format("SELECT format('REVOKE ALL ON DATABASE %I FROM PUBLIC', $1::text)").bind(database);
                let runtime = [
                    "SELECT format('GRANT CONNECT, TEMPORARY ON DATABASE %2$I TO %2$I', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO %I', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT USAGE, SELECT ON SEQUENCES TO %I', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC', $1::text, $2::text)",
                    "SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT EXECUTE ON FUNCTIONS TO %I', $1::text, $2::text)",
                ];
                let runtime = runtime.into_iter().filter(|_| owner != database).map(|template| format(template).bind(owner).bind(database));
                (iter::once(revoked).chain(runtime).collect(), database, None)
            }
            Step::CreateExtension { database, name } => (vec![format("SELECT format('CREATE EXTENSION IF NOT EXISTS %I', $1::text)").bind(name)], database, None),
            Step::Install { database, mover } => (vec![format("SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(mover)], database, None),
            Step::Queue { database, row: Row { name, stream, home: Home::Here(retention) } } => {
                let homed = format("SELECT format('SELECT zirbana.home(%L, %L, %L::interval)', $1::text, $2::bool, $3::text)").bind(name).bind(*stream);
                (vec![homed.bind(format!("{} microseconds", retention.as_micros()))], database, None)
            }
            Step::Queue { database, row: Row { name, stream, home: Home::There { receiver } } } => {
                let sent = "SELECT format('INSERT INTO zirbana.queue (name, home, stream, receiver) VALUES (%L, false, %L, %L) \
                     ON CONFLICT (name) DO UPDATE SET home = false, stream = excluded.stream, receiver = excluded.receiver', $1::text, $2::bool, $3::text)";
                (vec![format(sent).bind(name).bind(*stream).bind(receiver)], database, None)
            }
            Step::Use { database, role } => {
                let used = [
                    "SELECT format('GRANT USAGE ON SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zirbana TO %I', $1::text)",
                    "SELECT format('GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA zirbana TO %I', $1::text)",
                ];
                (used.into_iter().map(|template| format(template).bind(role)).collect(), database, None)
            }
            Step::Send { database, role } => {
                let sending = [
                    format("SELECT format('GRANT CONNECT ON DATABASE %I TO %I', $1::text, $2::text)").bind(database).bind(role),
                    format("SELECT format('GRANT USAGE ON SCHEMA zirbana TO %I', $1::text)").bind(role),
                    format("SELECT format('GRANT EXECUTE ON FUNCTION zirbana.send, zirbana.emit TO %I', $1::text)").bind(role),
                ];
                (sending.into(), database, None)
            }
            Step::Apply { database, files, hash } => (vec![format("SELECT format('COMMENT ON DATABASE %I IS %L', $1::text, $2::text)").bind(database).bind(hash)], database, Some(files)),
        };
        // A folder runs as its migrator, and every other step as `postgres`.
        let role = files.map_or_else(|| SUPERUSER.to_owned(), |_| zirbana_planner::share::migrator(database));
        let password = if files.is_some() { kept(&role)? } else { address.password };
        let (mut connection, on) = (session(address.server, &role, password, database).await?, refused(&role, database));
        match files {
            None =>
                for written in statements {
                    issued(&mut connection, written).await.map_err(&on)?;
                },
            Some(files) => {
                let mut transaction = connection.begin().await.map_err(&on)?;
                for (file, bytes) in files {
                    let text = String::from_utf8(bytes.clone()).map_err(|source| ShareError::Text { file: file.clone(), source })?;
                    sqlx::raw_sql(AssertSqlSafe(text)).execute(&mut *transaction).await.map_err(&on)?;
                }
                for written in statements {
                    issued(&mut transaction, written).await.map_err(&on)?;
                }
                transaction.commit().await.map_err(&on)?;
            }
        }
        connection.close().await.map_err(on)?;
        if let Step::Install { database: installing, mover } = step {
            installed(address.server, installing, mover, kept(mover)?).await?;
        }
    }
    Ok(())
}

/// Whether `pg_database` holds `database` marked as a template, or none of its name, read as `postgres` at the server's port (decision 289).
pub async fn templated(address: &Address<'_>, database: &str) -> Result<Option<bool>, ShareError> {
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = session(address.server, SUPERUSER, address.password, SUPERUSER).await?;
    let marked = sqlx::query_scalar::<_, bool>("SELECT datistemplate FROM pg_database WHERE datname = $1").bind(database).fetch_optional(&mut admin).await.map_err(&administered)?;
    admin.close().await.map_err(administered)?;
    Ok(marked)
}

/// What a fixture asks of its server beside its template's share, each statement run as `postgres` at the server's port (decisions 278, 289, and
/// 570).
#[derive(Debug, Clone, Copy)]
pub enum Fixture<'fixture> {
    /// `ALTER DATABASE … IS_TEMPLATE true ALLOW_CONNECTIONS false` of a template once its share is made.
    Template { database: &'fixture str },
    /// A copy of `template`: `CREATE ROLE … LOGIN PASSWORD … IN ROLE` the template's runtime role, so it holds what the template's grants give
    /// that role, `CREATE DATABASE … OWNER … TEMPLATE … STRATEGY WAL_LOG` under the role of its name, and `REVOKE ALL ON DATABASE … FROM PUBLIC`.
    Copy { database: &'fixture str, template: &'fixture str, password: &'fixture SecretString },
    /// `DROP DATABASE … WITH (FORCE)` of a copy, and its role.
    Drop { database: &'fixture str },
    /// `DROP DATABASE … WITH (FORCE)` of a template a killed process left unmarked, its roles kept, since a copy made before its kill holds
    /// grants to its runtime role.
    Unmade { database: &'fixture str },
}

/// Runs what a fixture asks, each statement written by the server's `format` as `created` writes its own.
pub async fn fixed(address: &Address<'_>, asked: Fixture<'_>) -> Result<(), ShareError> {
    let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
    let statements = match asked {
        Fixture::Template { database } => vec![format("SELECT format('ALTER DATABASE %I IS_TEMPLATE true ALLOW_CONNECTIONS false', $1::text)").bind(database)],
        Fixture::Copy { database, template, password } => vec![
            format("SELECT format('CREATE ROLE %I LOGIN PASSWORD %L IN ROLE %I', $1::text, $2::text, $3::text)").bind(database).bind(password.expose_secret()).bind(template),
            format("SELECT format('CREATE DATABASE %1$I OWNER %1$I TEMPLATE %2$I STRATEGY WAL_LOG', $1::text, $2::text)").bind(database).bind(template),
            format("SELECT format('REVOKE ALL ON DATABASE %I FROM PUBLIC', $1::text)").bind(database),
        ],
        Fixture::Drop { database } =>
            vec![format("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database), format("SELECT format('DROP ROLE IF EXISTS %I', $1::text)").bind(database)],
        Fixture::Unmade { database } => vec![format("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database)],
    };
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = session(address.server, SUPERUSER, address.password, SUPERUSER).await?;
    for written in statements {
        let statement = written.fetch_one(&mut admin).await.map_err(&administered)?;
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut admin).await.map_err(&administered)?;
    }
    admin.close().await.map_err(administered)
}

/// The next number of a fixture's copy on its server, so two test processes of one run never name one copy alike (decision 289).
///
/// It is read from the sequence `fixtures` of database `postgres`, made where the server holds none.
pub async fn numbered(address: &Address<'_>) -> Result<i64, ShareError> {
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = session(address.server, SUPERUSER, address.password, SUPERUSER).await?;
    sqlx::raw_sql("CREATE SEQUENCE IF NOT EXISTS fixtures").execute(&mut admin).await.map_err(&administered)?;
    let number = sqlx::query_scalar::<_, i64>("SELECT nextval('fixtures')").fetch_one(&mut admin).await.map_err(&administered)?;
    admin.close().await.map_err(administered)?;
    Ok(number)
}

/// Every file under a share's folder by its path inside it, as the planner reads a folder, each followed through a link.
pub fn read(folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, ShareError> {
    let walked = ignore::WalkBuilder::new(folder).standard_filters(false).follow_links(true).build();
    walked.into_iter().try_fold(BTreeMap::new(), |mut files, entry| {
        let entry = entry.map_err(|source| ShareError::Folder { folder: folder.to_owned(), source })?;
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            let path = entry.path();
            let inside = path.strip_prefix(folder).map_err(io::Error::other)?;
            files.insert(inside.to_owned(), fs_err::read(path)?);
        }
        Ok(files)
    })
}
