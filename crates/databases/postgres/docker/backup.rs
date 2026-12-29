use core::{pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Read};

use bytesize::ByteSize;
use futures::future::{join, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use sqlx::{Connection, PgConnection, postgres::types::Oid, types::Json};
use tar::Archive;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::sleep;
use zirbana_docker::{Docker, DockerError, containers::exec::Limits, projects::Namespace};

use super::programs::{Session, TemporaryServer, WORKING_DIRECTORY};
use super::{Container, Identity, containers::Storage, containers::upload, free_bytes};
use crate::backup::{Inventory, Snapshot, VerifiedRestore};
use crate::databases::Claim;
use crate::server::{Server, execute, execute_formatted, identifier, literal, poll};
use crate::{configuration, errors::PostgresError, installation::MAX_IDENTIFIER_LENGTH, ownership::OwnershipComment};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const DIRECTORY: &str = "/tmp/postgres-snapshot";
const MANIFEST: &str = "/tmp/postgres-snapshot/manifest.json";

const CRON_DATABASE: &str = "contrib_regression";

pub(super) const JOBS: usize = 4;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
#[serde(rename_all = "kebab-case")]
pub enum ArchiveReader {
    #[display("PostgreSQL {major} or later with pg_restore, directory format, Zstandard and statistics support")]
    PgRestoreDirectoryZstdStatistics { major: u16 },
}

impl ArchiveReader {
    fn require(self, available: i32) -> Result<(), PostgresError> {
        let Self::PgRestoreDirectoryZstdStatistics { major } = self;
        (available >= i32::from(major)).ok_or_else(|| PostgresError::refused("archive", format_args!("requires {self}, found PostgreSQL {available}")))
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ArchivedDatabase {
    pub reader: ArchiveReader,
    pub bytes: u64,
    replica: Replica,
    pub inventory: Inventory,
}

#[derive(Debug)]
#[must_use]
pub struct Dump<'session> {
    pub snapshot: Snapshot,
    pub(super) session: Session<'session>,
    pub(super) exported: Option<String>,
    pub(super) jobs: usize,
}

#[derive(Debug)]
pub struct DatabaseCopy {
    pub identity: Identity,
    pub comment: Option<String>,
    pub limit: i32,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Replica {
    pub(super) roles: BTreeMap<String, Role>,
    pub(super) create: String,
    pub(super) prepare: Vec<String>,
    comment: Option<String>,
    schemas: Vec<u32>,
    access: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Role {
    comment: Option<String>,
    create: String,
    finish: Vec<String>,
}

impl Replica {
    pub(super) async fn read(connection: &mut PgConnection, template: bool) -> Result<Self, PostgresError> {
        Ok(sqlx::query_scalar::<_, Json<Self>>(include_str!("backup/replica.sql")).bind(template).fetch_one(connection).await?.0)
    }

    pub(super) fn create_roles(&self, held: &BTreeSet<String>) -> String {
        let missing = self.roles.iter().filter(|(name, _)| !held.contains(*name)).map(|(_, role)| role);
        missing.clone().map(|role| &role.create).chain(missing.flat_map(|role| &role.finish)).format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string()
    }

    pub(super) async fn create<'session>(&self, administrator: Session<'session>, target: &'session str, held: &BTreeSet<String>) -> Result<Session<'session>, PostgresError> {
        let created = format!("{}SELECT format({}, :'target') \\gexec\n", self.create_roles(held), literal(&self.create));
        administrator.psql(created.as_bytes(), &["-v", &format!("target={target}")]).await?;
        Ok(Session { database: target, ..administrator })
    }

    pub(super) fn preparation(&self) -> String { self.prepare.iter().chain(&self.access).join(";\n") }

    pub(super) async fn load(&self, session: Session<'_>, jobs: usize) -> Result<(), PostgresError> {
        session.psql(self.preparation().as_bytes(), &[]).await?;
        let listed = String::from_utf8_lossy_owned(session.run("pg_restore", &["--list", DIRECTORY], None).await?);
        let is_missing = |entry: &&str| !self.schemas.iter().any(|oid| entry.contains(&format!("; 2615 {oid} SCHEMA ")));
        let is_view = |entry: &&str| entry.splitn(4, ' ').nth(3).is_some_and(|object| object.starts_with("MATERIALIZED VIEW DATA "));
        let (views, objects) = listed.lines().filter(is_missing).partition::<Vec<_>, _>(is_view);
        let parallel = format!("--jobs={jobs}");
        let load = async |entries: Vec<&str>, on_error: &[&str]| {
            let arguments = [&["--dbname=", "--use-list=/dev/stdin", &parallel, "--no-subscriptions", "--no-tablespaces", "--statistics", DIRECTORY], on_error].concat();
            session.run("pg_restore", &arguments, Some(entries.join("\n").as_bytes())).await
        };
        load(objects, &["--exit-on-error"]).await?;
        match load(views, &[]).await {
            Err(PostgresError::Docker(failure)) if matches!(*failure, DockerError::Exited { .. }) => Ok(()),
            refreshed => refreshed.map(drop),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

impl Server<'_> {
    pub async fn dump(&self, database: &str, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> { self.snapshot(database, async |dump| dump.write(archive).await).await }

    pub async fn snapshot<T>(&self, database: &str, work: impl AsyncFnOnce(Dump<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        #[derive(Deserialize)]
        struct Exported {
            identity: String,
            captured: Timestamp,
            system: u64,
        }
        let container = self.container()?;
        let image = container.docker.image_of(&container.primary_name()).await?.portable();
        let options = self.options(database)?.options([("event_triggers", "off"), ("idle_in_transaction_session_timeout", "0"), ("search_path", "")]);
        let exporting = self.with_client(async |administrator| {
            let holding = self.with_options(options, async |connection| {
                let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
                let export = "SELECT jsonb_build_object('identity', pg_export_snapshot(), 'captured', transaction_timestamp(), 'system', (pg_control_system()).system_identifier)";
                let Json(Exported { identity, captured, system }) = sqlx::query_scalar::<_, Json<Exported>>(export).fetch_one(&mut *transaction).await?;
                self.system.filter(|&expected| expected != system).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found: system }))?;
                let settings = configuration::configured_settings(&mut transaction).await?;
                let snapshot = Snapshot { database: database.to_owned(), captured, system, image, settings };
                work(Dump { snapshot, session: Session { database, ..administrator }, exported: Some(identity), jobs: self.concurrency.get() }).await
            });
            holding.await
        });
        exporting.await
    }
}

impl Dump<'_> {
    pub async fn write(self, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> {
        #[derive(Deserialize)]
        struct Description {
            major: u16,
            bytes: u64,
            inventory: Inventory,
            replica: Replica,
        }
        const DESCRIPTION: &str = concat!(
            "SELECT jsonb_build_object('major', current_setting('server_version_num')::int / 10000, 'bytes', pg_database_size(current_database()), 'inventory', (",
            include_str!("backup/inventory.sql"),
            "), 'replica', (",
            include_str!("backup/replica.sql"),
            ")) \\bind false \\g\n"
        );
        let Self { snapshot, session, exported, jobs } = self;
        let shared = exported.as_deref().map_or_default(|identity| format!("SET TRANSACTION SNAPSHOT {}", literal(identity)));
        let describing = format!("SET search_path = '';\nBEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;\n{shared};\n{DESCRIPTION}");
        let parallel = format!("--jobs={jobs}");
        let arguments = ["--format=directory", &parallel, "--compress=zstd", "--no-sync", "--statistics", "--file", DIRECTORY];
        let arguments = arguments.into_iter().chain(exported.iter().flat_map(|identity| ["--snapshot", identity.as_str()])).collect_vec();
        let (description, relations, dumped) = tokio::join!(session.read::<Description>(describing.as_bytes()), session.count_rows(1, &shared), session.run("pg_dump", &arguments, None));
        dumped?;
        let (Description { major, bytes, inventory, replica }, (relations, contents)) = (description?, relations?);
        let reader = ArchiveReader::PgRestoreDirectoryZstdStatistics { major };
        let manifest = ArchivedDatabase { reader, bytes, replica, inventory: Inventory { relations, contents, ..inventory } };
        session.docker.upload(session.container, &[upload(MANIFEST, serde_json::to_vec(&manifest).map_err(std::io::Error::from)?)]).await?;
        session.docker.download_archive(session.container, DIRECTORY, archive).await?;
        Ok(snapshot)
    }
}

impl Session<'_> {
    async fn count_rows(self, sessions: usize, snapshot: &str) -> Result<(BTreeMap<String, u64>, BTreeMap<String, String>), PostgresError> {
        let counting = (0..sessions).map(async |session| {
            let variables = format!("\\set sessions {sessions}\n\\set session {session}\n\\set snapshot {}\n", literal(snapshot));
            self.read_lines::<Vec<(String, u64, String, String)>>(&[variables.as_bytes(), include_bytes!("backup/relations.sql")].concat(), &[]).await
        });
        let counted = join_all(counting).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let (rows, contents) = counted.into_iter().flatten().flatten().map(|(root, count, table, hash)| ((root, count), (table, hash))).unzip::<_, _, Vec<_>, _>();
        Ok((rows.into_iter().into_grouping_map().sum().into_iter().collect(), contents))
    }
}

// --- [RECOVERY]

pub fn archived_database(archive: impl Read) -> Result<ArchivedDatabase, PostgresError> {
    let mut archive = Archive::new(archive);
    let path = MANIFEST.trim_start_matches(WORKING_DIRECTORY).trim_start_matches('/');
    let manifest = archive.entries()?.process_results(|mut entries| entries.find(|entry| entry.path_bytes().as_ref() == path.as_bytes()))?;
    let entry = manifest.ok_or_else(|| PostgresError::refused("archive", "holds no manifest"))?;
    PostgresError::decode("archive manifest", Deserializer::from_reader(BufReader::new(entry)))
}

impl Server<'_> {
    pub async fn inventory(&self, database: &str) -> Result<Inventory, PostgresError> {
        self.with_client(async |administrator| {
            let options = self.options(database)?.options([("event_triggers", "off"), ("idle_in_transaction_session_timeout", "0"), ("search_path", "")]);
            self.with_options(options, async |connection| {
                let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
                self.cluster(&mut transaction, None).await?;
                let snapshot = sqlx::query_scalar::<_, String>("SELECT pg_export_snapshot()").fetch_one(&mut *transaction).await?;
                let Json(inventory) = sqlx::query_scalar::<_, Json<Inventory>>(include_str!("backup/inventory.sql")).fetch_one(&mut *transaction).await?;
                let shared = format!("SET TRANSACTION SNAPSHOT {}", literal(&snapshot));
                let (relations, contents) = Session { database, ..administrator }.count_rows(self.concurrency.get(), &shared).await?;
                Ok(Inventory { relations, contents, ..inventory })
            })
            .await
        })
        .await
    }

    pub async fn database_copies(&self, databases: &[&str]) -> Result<BTreeMap<String, DatabaseCopy>, PostgresError> {
        self.with_session(self.administrator.database, async |connection| {
            let system = self.cluster(connection, None).await?;
            let rows =
                sqlx::query_as::<_, (String, Oid, Option<String>, i32)>("SELECT datname::text, oid, shobj_description(oid, 'pg_database'), datconnlimit FROM pg_database WHERE datname = ANY($1)");
            Ok(rows
                .bind(databases)
                .fetch_all(connection)
                .await?
                .into_iter()
                .map(|(name, Oid(oid), comment, limit)| (name, DatabaseCopy { identity: Identity { system, oid }, comment, limit }))
                .collect())
        })
        .await
    }

    pub async fn restore_connections(&self, database: &str, identity: Identity, limit: i32) -> Result<(), PostgresError> {
        self.with_cluster(self.administrator.database, Some(identity.system), async |connection| {
            let mut change = connection.begin().await?;
            execute(&mut change, format!("ALTER DATABASE {} CONNECTION LIMIT {limit}", identifier(database))).await?;
            identified(&mut change, database, identity).await?;
            change.commit().await?;
            if limit == 0 {
                const END_SESSIONS: &str = "WITH sessions AS (SELECT pid, pg_terminate_backend(pid) FROM pg_stat_activity WHERE datid = $1 AND backend_type = 'client backend')
                    SELECT string_agg(pid::text, ', ') FROM sessions";
                let ending = poll(self.drain, async || {
                    let sessions = sqlx::query_scalar::<_, Option<String>>(END_SESSIONS).bind(Oid(identity.oid)).fetch_one(&mut *connection).await?;
                    Ok(sessions.map_or(Ok(()), Err))
                });
                ending.await?.map_err(|sessions| PostgresError::refused(database, format_args!("has sessions still writing: {}", sessions.unwrap_or_default())))?;
            }
            Ok(())
        })
        .await
    }

    pub async fn discard_recovery(&self, database: &str, identity: Identity) -> Result<(), PostgresError> {
        self.with_cluster(self.administrator.database, Some(identity.system), async |connection| {
            let find = sqlx::query_scalar::<_, String>("SELECT datname::text FROM pg_database WHERE datname = $1 OR oid = $2");
            match find.bind(database).bind(Oid(identity.oid)).fetch_optional(&mut *connection).await? {
                Some(_) => {
                    identified(connection, database, identity).await?;
                    Ok(execute(connection, format!("DROP DATABASE {} WITH (FORCE)", identifier(database))).await?)
                }
                None => Ok(()),
            }
        })
        .await
    }

    pub async fn recover(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str) -> Result<VerifiedRestore, PostgresError> { self.load_archive(archive, target, None).await }

    pub async fn recovery_identity(&self, system: u64) -> Result<Identity, PostgresError> {
        self.with_cluster(self.administrator.database, Some(system), async |connection| {
            let occupied = sqlx::query_scalar::<_, Oid>("SELECT oid FROM pg_database").fetch_all(connection).await?.into_iter().map(|Oid(oid)| oid).collect::<BTreeSet<_>>();
            let mut random = UnwrapErr(SysRng);
            let oid = core::iter::repeat_with(|| random.random_range((u32::MAX / 2 + 1)..=u32::MAX)).find(|oid| !occupied.contains(oid));
            Ok(Identity { system, oid: oid.ok_or_else(|| PostgresError::refused("restore", "has no available database identity"))? })
        })
        .await
    }

    pub async fn stage_recovery(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str, marker: &str, identity: Identity) -> Result<VerifiedRestore, PostgresError> {
        self.load_archive(archive, target, Some((marker, identity))).await
    }

    pub async fn discard_staged_recovery(&self, target: &str, marker: &str, identity: Identity) -> Result<(), PostgresError> {
        self.with_cluster(self.administrator.database, Some(identity.system), async |connection| {
            let provisional = format!("recovering {target}");
            let (locked, ..) = reserve_recovery(connection, &provisional, target).await?;
            locked.ok_or_else(|| PostgresError::refused(target, "is being recovered by another session"))?;
            discard(connection, &provisional, Oid(identity.oid), Some((target, marker))).await
        })
        .await
    }

    async fn load_archive(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str, stage: Option<(&str, Identity)>) -> Result<VerifiedRestore, PostgresError> {
        let container = self.container()?;
        let provisional = format!("recovering {target}");
        let recovering = async |connection: &mut PgConnection| {
            let (locked, exists, reserved) = reserve_recovery(connection, &provisional, target).await?;
            let refusals = [
                (provisional.len() > MAX_IDENTIFIER_LENGTH).then(|| format!("needs a shorter name, at most {} bytes", MAX_IDENTIFIER_LENGTH + target.len() - provisional.len())),
                (!locked).then(|| "is being recovered by another session".to_owned()),
                exists.then(|| "already exists".to_owned()),
            ];
            PostgresError::unless(format_args!("database `{target}`"), refusals.into_iter().flatten())?;
            let oid = stage.map_or(reserved, |(_, identity)| Oid(identity.oid));
            let staged = stage.map(|(marker, _)| (target, marker));
            let restoring = async |administrator: Session<'_>| {
                let manifest = administrator.receive(&container.project.namespace, archive).await?;
                discard(&mut *connection, &provisional, oid, staged).await?;
                let (held, _) = manifest.admit(&mut *connection, target, (container, self.owner)).await?;
                execute(&mut *connection, manifest.replica.create_roles(&held)).await?;
                let filled = self.fill(&mut *connection, administrator, &manifest, target, &provisional, (oid, stage.map(|(marker, _)| marker))).await;
                let discarding = async {
                    discard(&mut *connection, &provisional, oid, staged).await?;
                    let mut created = manifest.replica.roles.keys().filter(|name| !held.contains(*name)).map(|name| format!("DROP ROLE {}", identifier(name)));
                    Ok(execute(&mut *connection, created.join("; ")).await?)
                };
                match filled {
                    Err(source) => PostgresError::cleaned(Err(source), discarding.await),
                    verified => verified,
                }
            };
            self.with_client(restoring).await
        };
        self.with_cluster(self.administrator.database, stage.map(|(_, identity)| identity.system), recovering).await
    }

    async fn fill(
        &self,
        connection: &mut PgConnection,
        administrator: Session<'_>,
        manifest: &ArchivedDatabase,
        target: &str,
        provisional: &str,
        (Oid(oid), marker): (Oid, Option<&str>),
    ) -> Result<VerifiedRestore, PostgresError> {
        let Replica { create, comment, .. } = &manifest.replica;
        let statement = format!("{create} OID {oid} ALLOW_CONNECTIONS false");
        execute_formatted(&mut *connection, sqlx::query_scalar("SELECT format($1, $2)").bind(statement).bind(provisional)).await?;
        let filled = manifest.required_name().unwrap_or(provisional);
        let [created, held, named] = [provisional, filled, target].map(identifier);
        let rename = manifest.required_name().map_or_default(|_| format!("; ALTER DATABASE {created} RENAME TO {held}"));
        let limit = marker.map_or("", |_| " CONNECTION LIMIT 0");
        execute(&mut *connection, format!("COMMENT ON DATABASE {created} IS {}; ALTER DATABASE {created} ALLOW_CONNECTIONS true{limit}{rename}", literal(provisional))).await?;
        let verified = manifest.restore(Session { database: filled, ..administrator }, self.concurrency.get()).await?;
        let comment = marker.or(comment.as_deref()).map_or_else(|| "NULL".to_owned(), literal);
        self.rename(connection, &[filled], format!("ALTER DATABASE {held} RENAME TO {named}; COMMENT ON DATABASE {named} IS {comment}")).await.map(|()| verified)
    }

    pub async fn switch(&self, recovered: &str, serving: &str, retained: &str) -> Result<(), PostgresError> { self.exchange(recovered, serving, retained, None).await }

    pub async fn replace(&self, (recovered, oid): (&str, u32), (serving, previous): (&str, Identity), retained: &str, archived_comment: Option<&str>) -> Result<(), PostgresError> {
        let comment = archived_comment.map_or_else(|| "NULL".to_owned(), literal);
        self.exchange(recovered, serving, retained, Some((previous, oid, comment))).await
    }

    pub async fn admit_exchange(&self, recovered: &str, serving: &str, retained: &str) -> Result<(), PostgresError> {
        self.with_cluster(self.administrator.database, None, async |connection| admit_exchange(connection, recovered, serving, retained).await).await
    }

    async fn exchange(&self, recovered: &str, serving: &str, retained: &str, replacement: Option<(Identity, u32, String)>) -> Result<(), PostgresError> {
        let system = replacement.as_ref().map(|(previous, ..)| previous.system);
        let exchanging = async |connection: &mut PgConnection| {
            admit_exchange(connection, recovered, serving, retained).await?;
            let [serving_name, retained_name, recovered_name] = [serving, retained, recovered].map(identifier);
            let offline = replacement.as_ref().map_or_default(|(_, _, comment)| format!("; ALTER DATABASE {retained_name} ALLOW_CONNECTIONS false; COMMENT ON DATABASE {serving_name} IS {comment}"));
            let exchanged = format!("ALTER DATABASE {serving_name} RENAME TO {retained_name}; ALTER DATABASE {recovered_name} RENAME TO {serving_name}{offline}");
            let mut transaction = connection.begin().await?;
            if let Some((previous, oid, _)) = &replacement {
                identified(&mut transaction, serving, *previous).await?;
                identified(&mut transaction, recovered, Identity { oid: *oid, ..*previous }).await?;
            }
            self.rename(&mut transaction, &[serving, recovered], exchanged).await?;
            if let Some((previous, oid, _)) = replacement {
                identified(&mut transaction, retained, previous).await?;
                identified(&mut transaction, serving, Identity { oid, ..previous }).await?;
            }
            Ok(transaction.commit().await?)
        };
        self.with_cluster(self.administrator.database, system, exchanging).await
    }

    async fn rename(&self, connection: &mut PgConnection, databases: &[&str], statement: String) -> Result<(), PostgresError> {
        let lookup = sqlx::query_as::<_, (i64, Vec<Oid>, Vec<String>)>(
            "SELECT (pg_control_system()).system_identifier, array_agg(oid ORDER BY oid), array_agg(datname::text ORDER BY oid) FROM pg_database WHERE datname = ANY($1)",
        );
        let (system, oids, names) = lookup.bind(databases).fetch_one(&mut *connection).await?;
        let renaming = async |session: &mut PgConnection| {
            let ending = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                WHERE (datid, datname::text) IN (SELECT * FROM unnest($1::oid[], $2::text[])) AND backend_type IS DISTINCT FROM 'autovacuum worker'";
            let vacating = async {
                loop {
                    match sqlx::query(ending).bind(&oids).bind(&names).execute(&mut *session).await {
                        Ok(_) => sleep(Duration::from_millis(50)).await,
                        Err(stopped) => break PostgresError::from(stopped),
                    }
                }
            };
            let mut renamed = pin!(execute(connection, statement));
            tokio::select! {
                biased;
                outcome = &mut renamed => Ok(outcome?),
                stopped = vacating => renamed.await.map_err(|refused| PostgresError::independent(nev![refused.into(), stopped])),
            }
        };
        self.with_cluster(self.administrator.database, Some(system.cast_unsigned()), renaming).await
    }
}

async fn identified(connection: &mut PgConnection, database: &str, identity: Identity) -> Result<(), PostgresError> {
    let observed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1 AND oid = $2)");
    observed
        .bind(database)
        .bind(Oid(identity.oid))
        .fetch_one(connection)
        .await?
        .ok_or_else(|| PostgresError::refused(database, format_args!("does not hold database {} on cluster {}", identity.oid, identity.system)))
}

async fn admit_exchange(connection: &mut PgConnection, recovered: &str, serving: &str, retained: &str) -> Result<(), PostgresError> {
    let held = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(
        "SELECT ARRAY(SELECT datname::text FROM pg_database WHERE datname = ANY($1) ORDER BY datname COLLATE \"C\"), ARRAY(
            SELECT 'replication slot ' || slot_name FROM pg_replication_slots WHERE database = $2
            UNION ALL SELECT 'prepared transaction ' || gid FROM pg_prepared_xacts WHERE database = $2
            UNION ALL SELECT 'subscription ' || subname FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = $2) ORDER BY 1)",
    );
    let (databases, attached) = held.bind([recovered, serving, retained]).bind(serving).fetch_one(&mut *connection).await?;
    let refusals = [
        ([recovered, serving].contains(&retained) || !databases.iter().eq([recovered, serving].iter().sorted()))
            .then(|| format!("needs `{recovered}` to exist and `{retained}` to be free, where the server holds {}", databases.iter().format(", "))),
        (retained.len() > MAX_IDENTIFIER_LENGTH).then(|| format!("needs a name of at most {MAX_IDENTIFIER_LENGTH} bytes in place of `{retained}`")),
        (!attached.is_empty()).then(|| format!("still has {}, which would stay with the retired database", attached.iter().format(", "))),
    ];
    PostgresError::unless(format_args!("database `{serving}`"), refusals.into_iter().flatten())
}

async fn reserve_recovery(connection: &mut PgConnection, provisional: &str, target: &str) -> Result<(bool, bool, Oid), sqlx::Error> {
    let reserving = "WITH candidates AS (
            SELECT n, (((seed + n) & 2147483647) | 2147483648)::oid AS candidate
            FROM (SELECT hashtextextended($1, (pg_control_system()).system_identifier) & 2147483647 AS seed) s,
                 generate_series(0, (SELECT count(*) FROM pg_database) + (SELECT count(*) FROM pg_ls_dir('base'))) n
        )
        SELECT pg_try_advisory_lock(hashtextextended($1, 0)), EXISTS (SELECT FROM pg_database WHERE datname = $2),
            (SELECT candidate FROM candidates LEFT JOIN pg_database ON oid = candidate
             WHERE (oid IS NULL AND candidate::text NOT IN (SELECT pg_ls_dir('base'))) OR datname = $1 OR (datname = $3 AND shobj_description(oid, 'pg_database') = $1)
             ORDER BY n LIMIT 1)";
    sqlx::query_as(reserving).bind(provisional).bind(target).bind(CRON_DATABASE).fetch_one(connection).await
}

async fn discard(connection: &mut PgConnection, provisional: &str, oid: Oid, stage: Option<(&str, &str)>) -> Result<(), PostgresError> {
    let (target, marker) = stage.unzip();
    let left = "SELECT format('DROP DATABASE %I WITH (FORCE)', datname)
        FROM pg_database, LATERAL (SELECT shobj_description(oid, 'pg_database')) AS description(comment)
        WHERE oid = $3 AND (
            (datname IN ($1, $2) AND comment = $1) OR
            (datname = $1 AND comment IS NULL AND NOT datallowconn) OR
            (datname = $4 AND comment = $5))";
    Ok(execute_formatted(connection, sqlx::query_scalar(left).bind(provisional).bind(CRON_DATABASE).bind(oid).bind(target).bind(marker)).await?)
}

pub async fn rehearse(docker: &Docker, namespace: &Namespace, image: &str, snapshot: &Snapshot, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    let rehearsing = async |administrator: Session<'_>| {
        let (_, restored) = administrator.restore(namespace, &snapshot.database, archive).await?;
        let (database, jobs) = (identifier(&snapshot.database), format!("--jobs={JOBS}"));
        administrator.run("pg_amcheck", &["--database", &database, &jobs, "--install-missing", "--heapallindexed", "--checkunique"], None).await?;
        Ok(restored)
    };
    TemporaryServer { image, settings: &snapshot.settings, storage: Storage::Unsynced }.with_server(docker, namespace, rehearsing).await
}

impl<'run> Session<'run> {
    pub(super) async fn restore(self, namespace: &Namespace, database: &'run str, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(Self, VerifiedRestore), PostgresError> {
        let manifest = self.receive(namespace, archive).await?;
        manifest.reader.require(self.read(b"SELECT current_setting('server_version_num')::int / 10000").await?)?;
        self.require_space(manifest.bytes).await?;
        let session = manifest.replica.create(self, database, &BTreeSet::new()).await?;
        manifest.restore(session, JOBS).await.map(|restored| (session, restored))
    }

    pub(super) async fn require_space(self, needed: u64) -> Result<(), PostgresError> {
        let missing = free_bytes(self.docker, self.container).await?.filter(|&free| free < needed);
        PostgresError::unless("server", missing.map(|free| format!("needs {} free for a copy of the database, and its host has {}", ByteSize(needed), ByteSize(free))))
    }

    async fn receive(self, namespace: &Namespace, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<ArchivedDatabase, PostgresError> {
        self.docker.upload_archive(self.container, WORKING_DIRECTORY, archive).await?;
        let manifest = self.docker.read_file(namespace, self.container, MANIFEST, Limits { bytes: usize::MAX, .. }).await?.ok_or_else(|| PostgresError::refused("archive", "holds no manifest"))?;
        PostgresError::decode("archive manifest", Deserializer::from_slice(&manifest))
    }
}

impl ArchivedDatabase {
    #[must_use]
    pub fn comment(&self) -> Option<&str> { self.replica.comment.as_deref() }

    pub async fn required_bytes(&self, server: &Server<'_>, target: &str) -> Result<u64, PostgresError> {
        let container = server.container()?;
        server.with_cluster(server.administrator.database, None, async |connection| self.admit(connection, target, (container, server.owner)).await.map(|(_, bytes)| bytes)).await
    }

    fn required_name(&self) -> Option<&'static str> { self.inventory.extensions.contains_key("pg_cron").then_some(CRON_DATABASE) }

    async fn admit(&self, connection: &mut PgConnection, target: &str, (container, owner): (Container<'_>, &str)) -> Result<(BTreeSet<String>, u64), PostgresError> {
        let held = sqlx::query_as::<_, (Option<String>, Json<BTreeMap<String, Option<String>>>, i64, i32)>(
            "SELECT (SELECT coalesce('`' || shobj_description(oid, 'pg_database') || '`', 'another owner') FROM pg_database WHERE datname = $1),
                (SELECT coalesce(jsonb_object_agg(rolname, shobj_description(oid, 'pg_authid')), '{}') FROM pg_roles WHERE rolname = ANY($2)),
                pg_size_bytes(current_setting('max_wal_size')), current_setting('server_version_num')::int / 10000",
        );
        let recorded = &self.replica.roles;
        let (held, free) = join(held.bind(self.required_name()).bind(recorded.keys().collect_vec()).fetch_one(connection), container.free_bytes()).await;
        let ((holder, Json(roles), wal, major), free) = (held?, free?);
        self.reader.require(major)?;
        let unlike = roles.iter().filter(|(name, comment)| recorded.get(*name).is_some_and(|role| role.comment != **comment));
        let foreign = unlike.filter(|(_, comment)| OwnershipComment::decode(comment.as_deref(), owner).0 != Claim::Own).map(|(name, _)| name).join(", ");
        let needed = self.bytes.saturating_add(wal.cast_unsigned());
        let refusals = [
            holder.map(|holder| format!("needs the name `{CRON_DATABASE}` while it is restored, which {holder} holds")),
            (!foreign.is_empty()).then(|| format!("would give its data to {foreign}, which another owner manages here")),
            free.filter(|&free| free < needed).map(|free| format!("needs {} free, where the server has {}", ByteSize(needed), ByteSize(free))),
        ];
        PostgresError::unless(format_args!("database `{target}`"), refusals.into_iter().flatten())?;
        Ok((roles.into_keys().collect(), needed))
    }

    async fn restore(&self, session: Session<'_>, jobs: usize) -> Result<VerifiedRestore, PostgresError> {
        self.replica.load(session, jobs).await?;
        let query = concat!("SET search_path = '';\n", include_str!("backup/inventory.sql"));
        let (catalog, relations) = join(session.read::<Inventory>(query.as_bytes()), session.count_rows(jobs, "")).await;
        let (relations, contents) = relations?;
        self.inventory.verify(&Inventory { relations, contents, ..catalog? })
    }
}
