use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use serde::Deserialize;

use super::containers::{SETTINGS_FILE, upload};
use super::helpers::{Disposable, Helper, Session, WORKING_DIRECTORY, draw, with_disposable};
use crate::connection::{MAINTENANCE_SETTINGS, literal};
use crate::database_settings;
use crate::databases::{DatabaseRefusal, Effect};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::hazards::HazardKind;
use crate::installation::ADMINISTRATOR;
use crate::replica::Replica;
use crate::schema::changes::{Catalog, Changes, Lock};
use crate::schema::{Comparison, Pending, digest};
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

const EFFECTS: &str = include_str!("../schema/effects.sql");

const NOTED: &[u8] = b"SELECT coalesce(jsonb_agg(effects ORDER BY place), '[]') FROM \"folder effects\".effects;
DROP SCHEMA \"folder effects\" CASCADE;";

const REHEARSAL: &str = "SET search_path = '';\nSET check_function_bodies = off;\n";

const OWNER: &str = "SELECT format('CREATE ROLE %I', :'owner') WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = :'owner') \\gexec
ALTER ROLE :\"owner\" LOGIN CONNECTION LIMIT -1;
ALTER DATABASE :\"target\" OWNER TO :\"owner\";\n";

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
        let around = serde_json::json!([Catalog::QUERY, EFFECTS, self.reserved_schemas, image, settings, replica.create, replica.prepare]);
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
        database: &str,
        owner: &str,
        files: &[(PathBuf, Vec<u8>)],
        allowed: &BTreeSet<HazardKind>,
        planned: Option<(Pending<'_>, Option<&str>)>,
    ) -> Result<Option<Comparison>, PostgresError> {
        let Basis { live, replica, settings, image, digest: basis } = self.basis(database).await?;
        let (Pending { extensions, settings: stated }, known) = planned.unwrap_or_default();
        if extensions.is_empty() && stated.is_none() && known == Some(basis.as_str()) {
            return Ok(None);
        }
        let (container, password, restricted) = (self.container()?, draw(), format!("\\restrict {}", draw().expose_secret()));
        let scratch = Disposable { image, network: "none".to_owned(), password: &password, settings: &settings, in_memory: true };
        let limits = MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect_vec();
        let extended = extensions.iter().map(ExtensionChange::statement).join(";\n");
        let configured = stated.map_or_else(String::new, |wanted| {
            let changes = database_settings::CHANGES.replace("$1", &format!("{}::jsonb", literal(&serde_json::json!(wanted).to_string())));
            format!("SELECT changes FROM ({changes}) settled(unusable, changes) \\gexec\n")
        });
        let names = files.iter().map(|(file, _)| file.display().to_string()).collect_vec();
        let declaration = iter::zip(&names, files).map(|(name, (_, bytes))| upload(&format!("{WORKING_DIRECTORY}/{name}"), bytes.clone())).collect_vec();
        let comparing = async |helper: Helper<'_>| {
            let administrator = helper.administrator("127.0.0.1", ADMINISTRATOR, &password);
            let variables = [format!("owner={owner}"), format!("target={database}")];
            let variables = variables.each_ref().map(|variable| ["-v", variable]).concat();
            let created = async |held: &BTreeSet<String>, script: &str| {
                let copy = replica.create(administrator, database, held).await?;
                copy.psql(format!("{};\n{configured}{OWNER}{script}", replica.preparation()).as_bytes(), &variables).await.map(|_| copy)
            };
            let copy = created(&BTreeSet::new(), &format!("{extended};\n{EFFECTS}")).await?;
            let session = Session { user: owner, settings: &limits, ..copy };
            helper.docker.upload(helper.id, &declaration).await?;
            let opened = names.iter().map(|name| format!("SELECT pg_catalog.set_config('declaration.file', {}, false)", literal(name))).collect_vec();
            let run = iter::zip(&opened, &names).flat_map(|(opened, name)| ["-c", opened, "-f", name, "-c", "SELECT \"folder effects\".end_file()"]);
            session.psql(b"", &["-c", &restricted].into_iter().chain(run).collect_vec()).await?;
            let noted = PostgresError::decode::<Vec<Noted>>("psql", &copy.psql(NOTED, &[]).await?)?;
            let refused = noted.into_iter().map(|Noted { path, statement, effect }| DatabaseRefusal::SchemaStatement { database: database.to_owned(), path, statement, effect }.into());
            NEVec::try_from_vec(refused.collect()).map_or(Ok(()), |refused| Err(PostgresError::independent(refused)))?;
            let reserved = self.reserved_schemas.iter().map(|schema| literal(schema)).join(", ");
            let query = Catalog::QUERY.replace("$2", "NULL").replace("$1", &format!("ARRAY[{reserved}]::text[]"));
            let desired = copy.psql(format!("BEGIN;\n{};\n{query};\nCOMMIT;\n", Catalog::SETTINGS).as_bytes(), &[]).await?;
            let desired = PostgresError::decode::<Catalog>("psql", &desired)?;
            let changes = live.changes(&desired, database, allowed)?;
            let rehearsing = async {
                administrator.psql(b"DROP DATABASE :\"target\" WITH (FORCE)", &variables).await?;
                let restored = created(&replica.roles.keys().cloned().collect(), "").await?;
                session.psql(format!("{REHEARSAL}{}", live.created(database)?.statements().join(";\n")).as_bytes(), &[]).await?;
                restored.psql(extended.as_bytes(), &[]).await?;
                changes.rehearse(session).await
            };
            let is_rehearsed = planned.is_some() && !live.is_empty() && !changes.is_empty();
            let locks = OptionFuture::from(is_rehearsed.then_some(rehearsing)).await.unwrap_or(Ok(Vec::new()));
            Ok(Some(Comparison { changes, locks: locks.map_err(|failure: PostgresError| Report::new(failure).to_string()), desired }))
        };
        with_disposable(container.docker, &container.project.namespace, scratch, comparing).await
    }
}

impl Changes {
    async fn rehearse(&self, session: Session<'_>) -> Result<Vec<Lock>, PostgresError> {
        const HELD: &str = "SELECT pg_catalog.pg_stat_force_next_flush(), coalesce(jsonb_agg(jsonb_build_object('oid', c.oid, 'name', c.oid::regclass, 'filenode', c.relfilenode)), '[]') AS held
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE c.relkind IN ('r', 'p', 'm', 'v') AND n.nspname <> 'information_schema' AND NOT starts_with(n.nspname, 'pg_') \\gset";
        const LOCKS: &str = include_str!("../schema/locks.sql");
        let alone = |statement: &String| {
            format!("{HELD}\n\\set ON_ERROR_STOP 0\nBEGIN;\n{statement};\n\\if :ERROR\nROLLBACK;\n\\set ON_ERROR_STOP 1\n{statement};\n\\else\n\\set ON_ERROR_STOP 1\n{LOCKS};\nCOMMIT;\n\\endif\n")
        };
        let together = self.transactions.iter().map(|statements| format!("{HELD}\nBEGIN;\n{};\n{LOCKS};\nCOMMIT;\n", statements.join(";\n")));
        let script = self.before.iter().map(alone).chain(together).chain(self.online.iter().map(|online| alone(&online.statement))).join("");
        let printed = session.psql(format!("{REHEARSAL}{script}").as_bytes(), &[]).await?;
        let read = printed.split(|&byte| byte == b'\n').filter(|line| !line.is_empty()).map(|line| PostgresError::decode::<Vec<Lock>>("psql", line));
        Ok(read.collect::<Result<Vec<_>, _>>()?.concat())
    }
}
