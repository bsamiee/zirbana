use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, path::PathBuf};

use futures::future::OptionFuture;
use itertools::Itertools;
use secrecy::ExposeSecret;
use serde::Deserialize;

use super::programs::{Session, TemporaryServer, WORKING_DIRECTORY, random_password};
use super::{backup::Replica, containers::upload};
use crate::configuration;
use crate::connection::{MAINTENANCE_SETTINGS, Server, literal};
use crate::databases::{DatabaseRefusal, DeclaredSchema, Effect, Refusal, settings};
use crate::schema::changes::{Catalog, Changes, Lock, Step};
use crate::schema::{Comparison, Pending, digest};
use crate::{errors::PostgresError, extensions::ExtensionChange, hazards::HazardKind, installation::RoleNames};

// --- [VALUES] --------------------------------------------------------------------------

const EFFECTS: &str = include_str!("schema/declaration_effects.sql");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DeclarationEffect {
    path: PathBuf,
    statement: String,
    effect: Effect,
}

struct ComparisonInput {
    live: Catalog,
    replica: Replica,
    settings: BTreeMap<String, String>,
    image: String,
    digest: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    async fn read_comparison_input(&self, database: &str) -> Result<ComparisonInput, PostgresError> {
        let container = self.container()?;
        let unit = container.primary_name();
        let reading = self.endpoints.with_session(database, async |connection| {
            Ok((Catalog::read(&mut *connection, self.reserved_schemas, None).await?, Replica::read(&mut *connection).await?, configuration::configured_settings(connection).await?))
        });
        let (held, image) = tokio::join!(reading, container.docker.image_of(&unit));
        let ((live, replica, settings), image) = (held?, image?.id.to_string());
        let inputs = serde_json::json!([Catalog::QUERY, EFFECTS, self.reserved_schemas, image, settings, replica.create, replica.prepare]);
        let digest = digest(iter::once(inputs.to_string()).chain(live.compared()));
        Ok(ComparisonInput { live, replica, settings, image, digest })
    }

    pub(crate) async fn remaining_schema_changes(&self, database: &str, desired: &Catalog, allowed: &BTreeSet<HazardKind>) -> Result<(Changes, String), PostgresError> {
        let ComparisonInput { live, digest, .. } = self.read_comparison_input(database).await?;
        Ok((live.changes(desired, database, allowed)?, digest))
    }

    pub(crate) async fn session_format_settings(&self, database: &str, owner: &str) -> Result<String, PostgresError> {
        let container = self.container()?;
        let session = Session { docker: container.docker, container: &container.primary_name(), database, user: owner, settings: &[], .. };
        let printed = session.psql(b"SELECT string_agg(format('SET %I TO %L', name, setting), '; ') FROM pg_catalog.pg_settings WHERE name IN ('TimeZone', 'DateStyle')", &[]).await?;
        Ok(String::from_utf8_lossy_owned(printed))
    }

    pub(crate) async fn compare_schema(&self, database: &str, change: &DeclaredSchema, planned: Option<(Pending<'_>, Option<&str>)>) -> Result<Option<Comparison>, PostgresError> {
        let DeclaredSchema { roles: RoleNames { owner, .. }, files, allowed_hazards, .. } = change;
        let ComparisonInput { live, replica, settings, image, digest: basis } = self.read_comparison_input(database).await?;
        let (Pending { extensions, settings: stated }, known) = planned.unwrap_or_default();
        if extensions.is_empty() && stated.is_none() && known == Some(basis.as_str()) {
            return Ok(None);
        }
        let (container, restricted) = (self.container()?, format!("\\restrict {}", random_password().expose_secret()));
        let limits = MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect_vec();
        let extended = extensions.iter().map(ExtensionChange::statement).join(";\n");
        let configured = stated.map_or_else(String::new, |wanted| {
            let changes = settings::CHANGES.replace("$1", &format!("{}::jsonb", literal(&serde_json::json!(wanted).to_string())));
            format!("SELECT changes FROM ({changes}) settled(unusable, changes) \\gexec\n")
        });
        let names = files.iter().map(|(file, _)| file.display().to_string()).collect_vec();
        let declaration = iter::zip(&names, files).map(|(name, (_, bytes))| upload(&format!("{WORKING_DIRECTORY}/{name}"), bytes.clone())).collect_vec();
        let comparing = async |administrator: Session<'_>| {
            let variables = [format!("owner={owner}"), format!("target={database}")];
            let variables = variables.each_ref().map(|variable| ["-v", variable]).concat();
            let created = async |held: &BTreeSet<String>, script: &str| {
                let copy = replica.create(administrator, database, held).await?;
                let owned = "SELECT format('CREATE ROLE %I', :'owner') WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = :'owner') \\gexec
ALTER ROLE :\"owner\" LOGIN CONNECTION LIMIT -1;
ALTER DATABASE :\"target\" OWNER TO :\"owner\";";
                copy.psql(format!("{};\n{configured}{owned}\n{script}", replica.preparation()).as_bytes(), &variables).await.map(|_| copy)
            };
            let copy = created(&BTreeSet::new(), &format!("{extended};\n{EFFECTS}")).await?;
            let session = Session { user: owner, settings: &[&limits], ..copy };
            copy.docker.upload(copy.container, &declaration).await?;
            let opened = names.iter().map(|name| format!("SELECT pg_catalog.set_config('declaration.file', {}, false)", literal(name))).collect_vec();
            let run = iter::zip(&opened, &names).flat_map(|(opened, name)| ["-c", opened, "-f", name, "-c", "SELECT \"folder effects\".end_file()"]);
            session.psql(b"", &["-c", &restricted].into_iter().chain(run).collect_vec()).await?;
            let noting = b"SELECT coalesce(jsonb_agg(effects ORDER BY place), '[]') FROM \"folder effects\".effects; DROP SCHEMA \"folder effects\" CASCADE;";
            let noted = copy.read::<Vec<DeclarationEffect>>(noting).await?;
            let refused = noted
                .into_iter()
                .map(|DeclarationEffect { path, statement, effect }| DatabaseRefusal { database: database.to_owned(), reason: Refusal::SchemaStatement { path, statement, effect } }.into());
            PostgresError::all(refused)?;
            let reserved = self.reserved_schemas.iter().map(|schema| literal(schema)).join(", ");
            let query = Catalog::QUERY.replace("$2", "NULL").replace("$1", &format!("ARRAY[{reserved}]::text[]"));
            let desired = copy.read::<Catalog>(format!("BEGIN;\n{};\n{query};\nCOMMIT;\n", Catalog::SETTINGS).as_bytes()).await?;
            let changes = live.changes(&desired, database, allowed_hazards)?;
            let rehearsing = async {
                administrator.psql(b"DROP DATABASE :\"target\" WITH (FORCE)", &variables).await?;
                let restored = created(&replica.roles.keys().cloned().collect(), "").await?;
                let session = Session { settings: &[MAINTENANCE_SETTINGS, &[("search_path", ""), ("check_function_bodies", "off")]], ..session };
                session.psql(live.created(database)?.statements().join(";\n").as_bytes(), &[]).await?;
                restored.psql(extended.as_bytes(), &[]).await?;
                changes.rehearse(session).await
            };
            let is_rehearsed = planned.is_some() && !live.is_empty() && !changes.is_empty();
            let locks = OptionFuture::from(is_rehearsed.then_some(rehearsing)).await.unwrap_or(Ok(Vec::new()));
            Ok(Some(Comparison { changes, locks: locks.map_err(|failure: PostgresError| Report::new(failure).to_string()), desired }))
        };
        TemporaryServer { image: &image, settings: &settings, in_memory: true }.with_server(container.docker, &container.project.namespace, comparing).await
    }
}

impl Changes {
    async fn rehearse(&self, session: Session<'_>) -> Result<Vec<Lock>, PostgresError> {
        const HELD: &str = "SELECT pg_catalog.pg_stat_force_next_flush(), coalesce(jsonb_agg(jsonb_build_object('oid', c.oid, 'name', c.oid::regclass, 'filenode', c.relfilenode)), '[]') AS held
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE c.relkind IN ('r', 'p', 'm', 'v') AND n.nspname <> 'information_schema' AND NOT starts_with(n.nspname, 'pg_') \\gset";
        const LOCKS: &str = include_str!("schema/lock_report.sql");
        let script =
            self.steps.iter().map(|step| match step {
                Step::Alone(statement) => format!(
                    "{HELD}\n\\set ON_ERROR_STOP 0\nBEGIN;\n{statement};\n\\if :ERROR\nROLLBACK;\n\\set ON_ERROR_STOP 1\n{statement};\n\\else\n\\set ON_ERROR_STOP 1\n{LOCKS};\nCOMMIT;\n\\endif\n"
                ),
                Step::Transaction(statements) => format!("{HELD}\nBEGIN;\n{};\n{LOCKS};\nCOMMIT;\n", statements.join(";\n")),
            });
        let script = script.collect_vec().concat();
        Ok(session.read_lines::<Vec<Lock>>(script.as_bytes()).await?.concat())
    }
}
