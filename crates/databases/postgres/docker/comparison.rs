use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use bollard::models::ExecConfig;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use serde::Deserialize;

use super::containers::SETTINGS_FILE;
use super::helpers::{Disposable, Helper, Session, draw, with_disposable};
use crate::connection::{ADMINISTRATOR, MAINTENANCE_SETTINGS, literal};
use crate::database_settings;
use crate::databases::{DatabaseRefusal, Effect};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::replica::Replica;
use crate::schema::changes::{Catalog, Changes, HazardKind, Lock};
use crate::schema::{Comparison, digest};
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

const REHEARSAL: &str = "SET search_path = '';\nSET check_function_bodies = off;\n";

const EFFECTS: &str = include_str!("../schema/effects.sql");

const NOTED: &[u8] = b"SELECT coalesce(jsonb_agg(effects ORDER BY place), '[]') FROM \"folder effects\".effects;
DROP SCHEMA \"folder effects\" CASCADE;";

const OWNER: &[u8] = b"SELECT format('CREATE ROLE %I', :'owner') WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = :'owner') \\gexec
\\getenv password PGPASSWORD
ALTER ROLE :\"owner\" LOGIN PASSWORD :'password' CONNECTION LIMIT -1;
ALTER DATABASE :\"target\" OWNER TO :\"owner\";";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Noted {
    path: PathBuf,
    statement: String,
    effect: Effect,
}

struct Basis {
    live: Catalog,
    replica: Replica,
    settings: BTreeMap<String, String>,
    image: String,
    digest: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    async fn basis(&self, database: &str) -> Result<Basis, PostgresError> {
        let container = self.container()?;
        let reading = self.endpoints.with_session(database, async |connection| {
            Ok((Catalog::read(&mut *connection, self.reserved_schemas, None).await?, Replica::read(&mut *connection).await?, SETTINGS_FILE.stated(connection).await?))
        });
        let (held, image) = tokio::join!(reading, container.image());
        let ((live, replica, settings), image) = (held?, image?);
        let around = serde_json::json!([Catalog::QUERY, EFFECTS, self.reserved_schemas, image, settings, replica.create, replica.prepare, replica.roles.keys().collect_vec()]);
        let digest = digest(iter::once(around.to_string()).chain(live.compared()));
        Ok(Basis { live, replica, settings, image, digest })
    }

    pub(crate) async fn remaining(&self, database: &str, desired: &Catalog, allowed: &BTreeSet<HazardKind>) -> Result<(Changes, String), PostgresError> {
        let Basis { live, digest, .. } = self.basis(database).await?;
        Ok((live.changes(desired, database, allowed)?, digest))
    }

    pub(crate) async fn formats(&self, database: &str, owner: &str) -> Result<String, PostgresError> {
        const FORMATS: &str = "SELECT string_agg(format('SET %I TO %L', name, setting), '; ') FROM pg_catalog.pg_settings WHERE name IN ('TimeZone', 'DateStyle')";
        let container = self.container()?;
        let command = ["psql", "-XqAt", "-c", FORMATS].map(str::to_owned).into();
        let environment = vec![format!("PGDATABASE={database}"), format!("PGUSER={owner}")];
        let printed = container.docker.output(&container.unit(), ExecConfig { cmd: Some(command), env: Some(environment), ..ExecConfig::default() }).await?;
        Ok(String::from_utf8_lossy(&printed).into_owned())
    }

    pub(crate) async fn compare(
        &self,
        (database, owner): (&str, &str),
        files: &[(PathBuf, Vec<u8>)],
        (extensions, configured): (&[ExtensionChange], Option<&BTreeMap<String, String>>),
        allowed: &BTreeSet<HazardKind>,
        known: Option<&str>,
    ) -> Result<Option<Comparison>, PostgresError> {
        let basis = self.basis(database).await?;
        if extensions.is_empty() && configured.is_none() && known == Some(&basis.digest) {
            return Ok(None);
        }
        let Basis { live, replica, settings, image, .. } = basis;
        let text = |(file, bytes): &(PathBuf, Vec<u8>)| {
            let refused = |reason: String| PostgresError::refused(format_args!("SQL file `{}`", file.display()), reason);
            let sql = str::from_utf8(bytes).map_err(|source| refused(source.to_string()))?;
            let name = file.to_str().ok_or_else(|| refused("has a name that is no UTF-8".to_owned()))?;
            Ok(format!("SELECT pg_catalog.set_config('declaration.file', {}, false);\n{sql}\n;\nSELECT \"folder effects\".end_file();", literal(name)))
        };
        let texts = files.iter().map(text).collect::<Result<Vec<_>, PostgresError>>()?;
        let (container, password, fence) = (self.container()?, draw(), draw());
        let fence = fence.expose_secret();
        let shadow = Disposable { image, network: container.project.network().name, password: &password, settings: &settings, in_memory: true };
        let limits = MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
        let extended = extensions.iter().map(ExtensionChange::statement).join(";\n");
        let configured = configured.map(|stated| {
            format!("SELECT changes FROM ({}) settled(unusable, changes) \\gexec\n", database_settings::CHANGES.replace("$1", &format!("{}::jsonb", literal(&serde_json::json!(stated).to_string()))))
        });
        let prepared = format!("{};\n{}", replica.prepare.join(";\n"), configured.unwrap_or_default());
        let comparing = async |helper: Helper<'_>| {
            let administrator = helper.administrator("127.0.0.1", ADMINISTRATOR, &password);
            let names = [format!("owner={owner}"), format!("target={database}")];
            let variables = names.each_ref().map(|name| ["-v", name]).concat();
            let created = async |held: &BTreeSet<String>| {
                let scratch = replica.create(administrator, database, held).await?;
                scratch.psql(prepared.as_bytes(), &[]).await?;
                scratch.psql(OWNER, &variables).await.map(|_| scratch)
            };
            let scratch = created(&BTreeSet::new()).await?;
            scratch.psql(format!("{extended};\n{EFFECTS}").as_bytes(), &[]).await?;
            let session = Session { user: owner, settings: &limits, ..scratch };
            let declaration = format!("\\restrict {fence}\nBEGIN;\n{}\nCOMMIT;\n\\unrestrict {fence}\n", texts.join("\n"));
            session.psql(declaration.as_bytes(), &[]).await?;
            let noted = PostgresError::decode::<Vec<Noted>>("psql", &scratch.psql(NOTED, &[]).await?)?;
            let refused = noted.into_iter().map(|Noted { path, statement, effect }| DatabaseRefusal::SchemaStatement { database: database.to_owned(), path, statement, effect }.into());
            NEVec::try_from_vec(refused.collect()).map_or(Ok(()), |refused| Err(PostgresError::independent(refused)))?;
            let reserved = self.reserved_schemas.iter().format_with(",", |name, out| out(&format_args!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))));
            let query = format!("BEGIN;\n{};\n{}\n\\bind :reserved \\g\nCOMMIT;\n", Catalog::SETTINGS, Catalog::QUERY.replace("$2", "NULL"));
            let desired = PostgresError::decode::<Catalog>("psql", &scratch.psql(query.as_bytes(), &["-v", &format!("reserved={{{reserved}}}")]).await?)?;
            let changes = live.changes(&desired, database, allowed)?;
            if live.is_empty() || changes.is_empty() {
                return Ok(Some(Comparison { changes, locks: Ok(Vec::new()), desired }));
            }
            let rehearsing = async {
                administrator.psql(b"DROP DATABASE :\"target\" WITH (FORCE)", &variables).await?;
                let restored = created(&replica.roles.keys().cloned().collect()).await?;
                session.psql(format!("{REHEARSAL}{}", live.created(database)?.statements().join(";\n")).as_bytes(), &[]).await?;
                restored.psql(extended.as_bytes(), &[]).await?;
                changes.rehearse(session).await
            };
            let locks = rehearsing.await.map_err(|failure: PostgresError| Report::new(failure).to_string());
            Ok(Some(Comparison { changes, locks, desired }))
        };
        with_disposable(container.docker, &container.project.namespace, shadow, comparing).await
    }
}

impl Changes {
    async fn rehearse(&self, session: Session<'_>) -> Result<Vec<Lock>, PostgresError> {
        const HELD: &str = "SELECT pg_catalog.pg_stat_force_next_flush(), coalesce(jsonb_agg(jsonb_build_object('oid', c.oid, 'name', c.oid::regclass, 'filenode', c.relfilenode)), '[]') AS held
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'm', 'v') AND n.nspname <> 'information_schema' AND NOT starts_with(n.nspname, 'pg_') \\gset";
        const LOCKS: &str = include_str!("../schema/locks.sql");
        let alone = |statement: &String| {
            format!(
                "{HELD}\n\\set ON_ERROR_STOP 0\nBEGIN;\n{statement};\n\\if :ERROR\nROLLBACK;\n\\set ON_ERROR_STOP 1\n{statement};\n\\else\n\\set ON_ERROR_STOP 1\n{LOCKS};\nCOMMIT;\n\\endif\n"
            )
        };
        let together = (!self.together.is_empty()).then(|| format!("{HELD}\nBEGIN;\n{};\n{LOCKS};\nCOMMIT;\n", self.together.join(";\n")));
        let script = self.before.iter().map(alone).chain(together).chain(self.online.iter().map(|online| alone(&online.statement))).join("");
        let printed = session.psql(format!("{REHEARSAL}{script}").as_bytes(), &[]).await?;
        let read = printed.split(|&byte| byte == b'\n').filter(|line| !line.is_empty()).map(|line| PostgresError::decode::<Vec<Lock>>("psql", line));
        Ok(read.collect::<Result<Vec<_>, _>>()?.concat())
    }
}
