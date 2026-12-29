use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{borrow::Cow, error::Report, path::PathBuf};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use sqlx::{Connection, PgConnection};
use zirbana_docker::{Docker, projects::Namespace};

use super::programs::{Session, TemporaryServer, WORKING_DIRECTORY, limits};
use super::{backup::Replica, containers::Storage, containers::upload};
use crate::databases::{DatabaseRefusal, DeclaredSchema, Effect, Refusal, settings};
use crate::schema::changes::{Catalog, Changes, Lock, Step};
use crate::schema::{Comparison, Pending, Reviewed, SchemaRequest};
use crate::server::{MAINTENANCE_SETTINGS, Server, execute, literal, milliseconds};
use crate::{configuration, errors::PostgresError, extensions::ExtensionChange, installation::RoleNames, maintenance, roles::random_password};

// --- [VALUES] --------------------------------------------------------------------------

const EFFECTS: &str = include_str!("schema/declaration_effects.sql");

const CLUSTER: &[u8] = b"SELECT jsonb_build_array(current_setting('server_version_num')::int / 10000, (SELECT jsonb_agg(rolname) FROM pg_catalog.pg_roles))";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DeclarationEffect {
    path: PathBuf,
    statement: String,
    effect: Effect,
}

struct ComparisonServer<'run> {
    docker: &'run Docker,
    namespace: &'run Namespace,
    image: String,
    settings: BTreeMap<String, String>,
    reserved_schemas: &'run [&'run str],
}

struct ComparisonInput {
    live: Catalog,
    replica: Replica,
    major: i32,
    basis: String,
    inputs: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMPARISON]

impl ComparisonServer<'_> {
    async fn read(&self, connection: &mut PgConnection, creating: bool) -> Result<ComparisonInput, PostgresError> {
        let major = sqlx::query_scalar("SELECT current_setting('server_version_num')::int / 10000").fetch_one(&mut *connection).await?;
        let live = Catalog::read(&mut *connection, self.reserved_schemas, None).await?;
        let replica = Replica::read(connection, creating).await?;
        let inputs = serde_json::json!([Catalog::QUERY, EFFECTS, self.reserved_schemas, self.image, self.settings, replica.create, replica.prepare]).to_string();
        let basis = live.basis(&inputs);
        Ok(ComparisonInput { live, replica, major, basis, inputs })
    }

    async fn with_server<T>(&self, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        TemporaryServer { image: &self.image, settings: &self.settings, storage: Storage::Memory }.with_server(self.docker, self.namespace, run).await
    }

    async fn evaluate(&self, administrator: Session<'_>, input: &ComparisonInput, database: &str, change: &DeclaredSchema, planned: Option<Pending<'_>>) -> Result<Comparison, PostgresError> {
        let DeclaredSchema { roles: RoleNames { owner, .. }, files, allowed_hazards, .. } = change;
        let Pending { creating, extensions, settings: stated } = planned.unwrap_or_default();
        let ComparisonInput { live, replica, major, basis, inputs } = input;
        let restricted = format!("\\restrict {}", random_password().expose_secret());
        let limits = limits();
        let extended = extensions.iter().map(ExtensionChange::statement).join(";\n");
        let configured = stated.map_or_else(String::new, |wanted| {
            let changes = settings::CHANGES.replace("$1", &format!("{}::jsonb", literal(&serde_json::json!(wanted).to_string())));
            format!("SELECT changes FROM ({changes}) settled(unusable, changes) \\gexec\n")
        });
        let names = files.iter().map(|(file, _)| file.display().to_string()).collect_vec();
        let declaration = iter::zip(&names, files).map(|(name, (_, bytes))| upload(&format!("{WORKING_DIRECTORY}/{name}"), bytes.clone())).collect_vec();
        let (supplied, held) = administrator.read::<(i32, BTreeSet<String>)>(CLUSTER).await?;
        let unlike = || PostgresError::refused(format_args!("database `{database}`"), format_args!("runs on PostgreSQL {major}, where the image that evaluates its schema has {supplied}"));
        (supplied == *major).ok_or_else(unlike)?;
        let variables = [format!("owner={owner}"), format!("target={database}")];
        let variables = variables.each_ref().map(|variable| ["-v", variable]).concat();
        let roles = change.roles.iter().unique().map(literal).join(", ");
        let created = async |held: &BTreeSet<String>| {
            let copy = replica.create(administrator, database, held).await?;
            let owned = format!(
                "SELECT format('CREATE ROLE %I', name) FROM unnest(ARRAY[{roles}]) name WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = name) \\gexec
ALTER ROLE :\"owner\" LOGIN CONNECTION LIMIT -1;
ALTER DATABASE :\"target\" OWNER TO :\"owner\";"
            );
            copy.psql(format!("{};\n{configured}{owned}", replica.preparation()).as_bytes(), &variables).await.map(|_| copy)
        };
        let copy = created(&held).await?;
        let reserved = self.reserved_schemas.iter().map(|schema| literal(schema)).join(", ");
        let query = Catalog::QUERY.replace("$2", "NULL").replace("$1", &format!("ARRAY[{reserved}]::text[]"));
        let catalog = format!("BEGIN;\n{};\n{query};\nCOMMIT;\n", Catalog::SETTINGS);
        if creating && copy.read::<Catalog>(catalog.as_bytes()).await? != *live {
            return Err(PostgresError::refused(format_args!("database `{database}`"), "its database template could not be reproduced for the schema review"));
        }
        copy.psql(format!("{extended};\n{EFFECTS}").as_bytes(), &[]).await?;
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
        let desired = copy.read::<Catalog>(catalog.as_bytes()).await?;
        let changes = live.planned(&desired, database, allowed_hazards, change.reviewed.as_ref())?;
        let rehearsing = async {
            administrator.psql(b"DROP DATABASE :\"target\" WITH (FORCE)", &variables).await?;
            let restored = created(&replica.roles.keys().cloned().collect()).await?;
            let session = Session { settings: &[MAINTENANCE_SETTINGS, &[("search_path", ""), ("check_function_bodies", "off")]], ..session };
            session.psql(live.creation(database)?.as_bytes(), &[]).await?;
            restored.psql(extended.as_bytes(), &[]).await?;
            changes.rehearse(session).await
        };
        let is_rehearsed = !creating && planned.is_some() && !live.is_empty() && !changes.is_empty();
        let locks = OptionFuture::from(is_rehearsed.then_some(rehearsing)).await.unwrap_or(Ok(Vec::new()));
        if let Some(Reviewed::Changes { locks: reviewed, .. }) = &change.reviewed {
            let mut prior = reviewed.iter();
            let covered = locks.as_ref().is_ok_and(|locks| locks.iter().all(|lock| prior.any(|held| held == lock)));
            covered.ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), "its schema locks differ from the review"))?;
        }
        let declared_basis = desired.basis(inputs);
        Ok(Comparison { changes, locks: locks.map_err(|failure: PostgresError| Report::new(failure).to_string()), observed_basis: basis.clone(), declared_basis, desired })
    }
}

// --- [PLANNING]

impl Server<'_> {
    async fn comparison_server(&self) -> Result<ComparisonServer<'_>, PostgresError> {
        let container = self.container()?;
        let unit = container.primary_name();
        let reading = self.with_cluster(self.administrator.database, None, async |connection| Ok(configuration::configured_settings(connection).await?));
        let (settings, image) = tokio::join!(reading, container.docker.image_of(&unit));
        Ok(ComparisonServer { docker: container.docker, namespace: &container.project.namespace, image: image?.id.to_string(), settings: settings?, reserved_schemas: self.reserved_schemas })
    }

    async fn comparison_input(&self, place: &ComparisonServer<'_>, database: &str) -> Result<ComparisonInput, PostgresError> {
        self.with_cluster(database, None, async |connection| place.read(connection, false).await).await
    }

    pub(crate) async fn plan_schemas(&self, requests: Vec<SchemaRequest<'_>>) -> BTreeMap<String, Result<Option<DeclaredSchema>, PostgresError>> {
        if requests.is_empty() {
            return BTreeMap::new();
        }
        let comparing = async {
            let place = self.comparison_server().await?;
            let inputs = stream::iter(&requests).map(async |request| self.changed_input(&place, request).await).buffered(self.concurrency.get()).collect::<Vec<_>>().await;
            let changed = iter::zip(&requests, &inputs).filter_map(|(request, input)| Some((request, input.as_ref().ok()?.as_ref()?))).collect_vec();
            let compared = match changed.as_slice() {
                [] => Vec::new(),
                changed => {
                    let evaluating = async |administrator: Session<'_>| {
                        let evaluated =
                            stream::iter(changed).then(async |&(SchemaRequest { database, schema, pending, .. }, input)| place.evaluate(administrator, input, database, schema, Some(*pending)).await);
                        Ok(evaluated.collect::<Vec<_>>().await)
                    };
                    Box::pin(place.with_server(evaluating)).await?
                }
            };
            Ok::<_, PostgresError>((inputs, compared))
        };
        match comparing.await {
            Ok((inputs, compared)) => {
                let mut compared = compared.into_iter();
                let outcomes = iter::zip(requests, inputs).map(|(request, input)| {
                    let comparison = input.and_then(|input| input.and_then(|_| compared.next()).transpose());
                    (request.database.to_owned(), request.planned(comparison))
                });
                outcomes.collect()
            }
            Err(failure) => {
                let refused = requests.into_iter().map(|request| {
                    let refusal = PostgresError::refused(format_args!("database `{}`", request.database), &failure);
                    (request.database.to_owned(), request.planned(Err(refusal)))
                });
                refused.collect()
            }
        }
    }

    async fn changed_input(&self, place: &ComparisonServer<'_>, SchemaRequest { database, schema, live, pending, .. }: &SchemaRequest<'_>) -> Result<Option<ComparisonInput>, PostgresError> {
        if pending.creating && matches!(schema.reviewed, Some(Reviewed::Changes { creating: false, .. })) {
            return Err(PostgresError::refused(format_args!("database `{database}`"), "its creation was outside the reviewed changes"));
        }
        let source = if pending.creating { "template1" } else { database };
        let input = self.with_cluster(source, None, async |connection| place.read(connection, pending.creating).await).await?;
        let applied = live.filter(|live| live.schema.digest() == Some(schema.digest.as_str())).and_then(|live| live.schema_basis.as_deref());
        let is_known = pending.extensions.is_empty() && pending.settings.is_none() && applied == Some(input.basis.as_str());
        Ok((!is_known).then_some(input))
    }

    // --- [EXECUTION]

    pub(crate) async fn apply_schema(&self, database: &str, change: &DeclaredSchema, password: &SecretString) -> Result<(), PostgresError> {
        let (place, owner) = (self.comparison_server().await?, change.roles.owner.as_str());
        let comparison = match change.compared.as_ref().and_then(|planned| planned.as_deref().ok()) {
            Some(planned) => Cow::Borrowed(planned),
            None => {
                let input = self.comparison_input(&place, database).await?;
                Cow::Owned(Box::pin(place.with_server(async |administrator| place.evaluate(administrator, &input, database, change, None).await)).await?)
            }
        };
        let formats = self.session_format_settings(database, owner).await?;
        let recorded = self.settle_schema(&place, (owner, password), database, change, &comparison, formats).await?;
        self.record_schema(database, &change.roles, &change.digest, recorded).await
    }

    async fn settle_schema(
        &self,
        place: &ComparisonServer<'_>,
        login: (&str, &SecretString),
        database: &str,
        change: &DeclaredSchema,
        compared: &Comparison,
        formats: String,
    ) -> Result<(String, String), PostgresError> {
        let remaining = async || {
            let ComparisonInput { live, basis, .. } = self.comparison_input(place, database).await?;
            Ok::<_, PostgresError>((live.planned(&compared.desired, database, &change.allowed_hazards, change.reviewed.as_ref())?, (basis, live.identity())))
        };
        let (changes, recorded) = remaining().await?;
        let settled = match changes.steps.as_slice() {
            [] => Ok(recorded),
            _ => match self.change_schema(login, database, (&changes, change.lock_timeout), formats).await {
                Ok(()) => remaining().await.and_then(|(left, recorded)| {
                    let unfinished = || PostgresError::refused(format_args!("database `{database}`"), format_args!("still differs from its declared schema: {left}"));
                    left.is_empty().then_some(recorded).ok_or_else(unfinished)
                }),
                Err(failure) => {
                    let (statement, source) = match failure {
                        PostgresError::SchemaApply { statement, source, .. } => (statement, source),
                        other => (changes.to_string(), Box::new(other)),
                    };
                    let left = self.comparison_input(place, database).await.and_then(|input| input.live.changes(&compared.desired, database, &change.allowed_hazards));
                    Err(PostgresError::SchemaApply { database: database.to_owned(), statement, source, remaining: Some(Box::new(left)) })
                }
            },
        };
        PostgresError::cleaned(settled, self.reconnect_pooler(Some(database), Duration::ZERO).await.map(drop))
    }

    async fn change_schema(&self, (owner, password): (&str, &SecretString), database: &str, (changes, lock_timeout): (&Changes, Duration), formats: String) -> Result<(), PostgresError> {
        let options = self.login(owner, password, database).maintenance_options(Duration::ZERO)?.options([("check_function_bodies", "off")]).extra_float_digits(None);
        let changing = self.with_options(options, async |connection| {
            execute(connection, formats).await?;
            for step in &changes.steps {
                match step {
                    Step::Alone(_) | Step::ConcurrentIndex { .. } =>
                        for statement in step.statements() {
                            maintenance::change(connection, database, statement.clone()).await?;
                        },
                    Step::Transaction(statements) => {
                        let mut transaction = connection.begin().await?;
                        execute(&mut transaction, format!("SET LOCAL lock_timeout = {}", milliseconds(lock_timeout))).await?;
                        for statement in statements {
                            maintenance::change(&mut transaction, database, statement.clone()).await?;
                        }
                        transaction.commit().await?;
                    }
                }
            }
            Ok(())
        });
        changing.await
    }

    async fn session_format_settings(&self, database: &str, owner: &str) -> Result<String, PostgresError> {
        let container = self.container()?;
        let session = Session { docker: container.docker, container: &container.primary_name(), database, user: owner, settings: &[], .. };
        let printed = session.psql(b"SELECT string_agg(format('SET %I TO %L', name, setting), '; ') FROM pg_catalog.pg_settings WHERE name IN ('TimeZone', 'DateStyle')", &[]).await?;
        Ok(String::from_utf8_lossy_owned(printed))
    }
}

impl SchemaRequest<'_> {
    fn planned(self, comparison: Result<Option<Comparison>, PostgresError>) -> Result<Option<DeclaredSchema>, PostgresError> {
        let is_unresolved = |failure: &PostgresError| {
            let is_final = matches!(failure, PostgresError::ClusterMismatch { .. } | PostgresError::Hazards { .. } | PostgresError::Database(_) | PostgresError::Independent(_));
            !self.pending.creating && self.is_early && self.schema.reviewed.is_none() && !is_final
        };
        let compared = match comparison {
            Err(failure) if is_unresolved(&failure) => Some(Err(Report::new(failure).to_string())),
            comparison => comparison?.map(|comparison| Ok(Box::new(comparison))),
        };
        Ok(compared.map(|compared| DeclaredSchema { compared: Some(compared), ..self.schema }))
    }
}

// --- [LOCKS]

impl Changes {
    async fn rehearse(&self, session: Session<'_>) -> Result<Vec<Lock>, PostgresError> {
        const HELD: &str = "SELECT pg_catalog.pg_stat_force_next_flush(), coalesce(jsonb_agg(jsonb_build_object('oid', c.oid, 'name', c.oid::regclass, 'filenode', c.relfilenode)), '[]') AS held
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE c.relkind IN ('r', 'p', 'm', 'v') AND n.nspname <> 'information_schema' AND NOT starts_with(n.nspname, 'pg_') \\gset";
        const LOCKS: &str = include_str!("schema/lock_report.sql");
        let alone = |statement| {
            format!("{HELD}\n\\set ON_ERROR_STOP 0\nBEGIN;\n{statement};\n\\if :ERROR\nROLLBACK;\n\\set ON_ERROR_STOP 1\n{statement};\n\\else\n\\set ON_ERROR_STOP 1\n{LOCKS};\nCOMMIT;\n\\endif\n")
        };
        let script = self.steps.iter().map(|step| match step {
            Step::Alone(_) | Step::ConcurrentIndex { .. } => step.statements().map(alone).collect(),
            Step::Transaction(statements) => format!("{HELD}\nBEGIN;\n{};\n{LOCKS};\nCOMMIT;\n", statements.join(";\n")),
        });
        let script = script.collect_vec().concat();
        Ok(session.read_lines::<Vec<Lock>>(script.as_bytes(), &[]).await?.concat())
    }
}
