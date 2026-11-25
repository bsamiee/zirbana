//! The database shares of a PostgreSQL instance through `sqlx` at its loopback ports.
//!
//! Each share is observed as the planner reads it, each step of a plan carried out as `postgres` or as a share's migrator, and a share's folder
//! read from this computer (decisions 275, 277, 329, 330, 337, 461, 462, 546, and 566).

use core::iter;
use core::net::Ipv4Addr;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret as _, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgSslMode};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, Connection as _, PgConnection, Postgres};
use zirbana_planner::share::{Bound, Database, IDLE, Login, Observed, Server, Step};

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
    /// Inside a database: whether a relation no extension made sits in its schemas, its extensions, and whether the default privileges of the
    /// migrator `$1` grant the runtime role `$2` what decision 330 states and leave `PUBLIC` no `EXECUTE`.
    const INSIDE: &str = "WITH acl AS (SELECT d.defaclobjtype::text AS kind, a.grantee, a.privilege_type FROM pg_default_acl d CROSS JOIN LATERAL aclexplode(d.defaclacl) a \
         WHERE d.defaclrole = (SELECT oid FROM pg_roles WHERE rolname = $1) AND d.defaclnamespace = 0) \
         SELECT EXISTS (SELECT FROM pg_class c JOIN pg_namespace s ON s.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
         AND c.relpersistence <> 't' AND s.nspname NOT IN ('pg_catalog', 'information_schema') \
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
        let roles = [spelling.to_owned(), zirbana_planner::share::migrator(spelling)];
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
                inside.close().await.map_err(within)?;
                let bound = connections.zip(temp).filter(|_| idled).map(|(connections, temp)| Bound { connections, temp });
                Some(Database { owner, comment, related, extensions: extensions.into_iter().collect(), public, granted: connects && defaulted, bound })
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
    }
    Ok(())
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
