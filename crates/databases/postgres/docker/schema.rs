use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use rand::distr::{Alphanumeric, SampleString};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};

use super::helpers::{Helper, Session};
use crate::connection::MAINTENANCE_SETTINGS;
use crate::databases::DatabaseChange;
use crate::errors::PostgresError;
use crate::schema::dependencies::SchemaCatalog;
use crate::schema::hazards::{HazardKind, SchemaPlan};
use crate::schema::{Changes, Comparison, milliseconds};
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

const PLANNER_SETTINGS: &str = "pgschema.toml";

const PLAN: &str = "plan.json";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn draw() -> SecretString { Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32).into() }

// --- [PLANNING]

impl Server<'_> {
    pub(crate) async fn schema_changes(&self, target: (&str, &str), files: &[(PathBuf, Vec<u8>)], allowed: &BTreeSet<HazardKind>) -> Result<Changes, PostgresError> {
        self.with_schema_plan(target, (files, allowed), async |_, changes| Ok(changes)).await
    }

    async fn with_schema_plan<T>(
        &self,
        (database, owner): (&str, &str),
        (files, allowed): (&[(PathBuf, Vec<u8>)], &BTreeSet<HazardKind>),
        run: impl AsyncFnOnce(Helper<'_>, Changes) -> Result<T, PostgresError>,
    ) -> Result<T, PostgresError> {
        let (name, password) = (self.container()?.name, draw());
        self.with_shadow(database, &password, async |helper| {
            let live = helper.administrator(name, database, self.endpoints.password);
            let scratch = helper.administrator("127.0.0.1", database, &password);
            let changes = self.compare(live, scratch, owner, files, allowed).await?;
            run(helper, changes).await
        })
        .await
    }

    async fn compare(&self, target: Session<'_>, scratch: Session<'_>, owner: &str, files: &[(PathBuf, Vec<u8>)], allowed: &BTreeSet<HazardKind>) -> Result<Changes, PostgresError> {
        prepare(target, scratch, owner).await?;
        let settings = MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
        Session { user: owner, settings: &settings, ..scratch }.psql(&transaction(files)?, &[]).await?;
        let desired = self.catalog(scratch).await?;
        desired.require_supported(target.database)?;
        let live = self.catalog(target).await?;
        let retained = live.retained_tables.keys().filter(|schema| !desired.names.contains(*schema)).map(String::as_str).collect::<Vec<_>>();
        if !retained.is_empty() {
            let schemas = format!("schemas={}", serde_json::Value::from(retained));
            scratch.psql(br"SELECT format('CREATE SCHEMA IF NOT EXISTS %I', value) FROM jsonb_array_elements_text(:'schemas'::jsonb) \gexec", &["-v", &schemas]).await?;
        }
        let arguments =
            ["--plan-db-state", "--plan-host", scratch.host, "--plan-db", scratch.database, "--plan-user", scratch.user, "--plan-sslmode", "disable", "--output-json", "stdout", "--no-color"];
        let mut plans = BTreeMap::new();
        for name in live.names.union(&desired.names) {
            let ignored = live.ignored_tables(&desired, name);
            self.write_settings(target.helper, &ignored).await?;
            let native = target.pgschema("plan", name, &arguments, Some(scratch.password)).await?;
            plans.extend(SchemaPlan::decode(name.clone(), native, ignored)?.map(|plan| (name.as_str(), plan)));
        }
        let schemas = live.order(&desired, target.database, plans, allowed)?;
        Ok(Changes { schemas, options: live.option_changes(&desired.options), desired_options: desired.options })
    }

    async fn catalog(&self, session: Session<'_>) -> Result<SchemaCatalog, PostgresError> {
        let reserved = format!("reserved={}", serde_json::Value::from(self.reserved_schemas));
        PostgresError::decode("psql", &session.psql(include_bytes!("../schema/dependencies.sql"), &["-v", &reserved]).await?)
    }

    async fn write_settings(&self, helper: Helper<'_>, ignored_tables: &[String]) -> Result<(), PostgresError> {
        let literal = |name: &str| name.chars().flat_map(|ch| matches!(ch, '!' | '*' | '?' | '[' | ']' | '\\').then_some('\\').into_iter().chain([ch])).collect::<String>();
        let schemas = serde_json::Value::from(self.reserved_schemas.iter().map(|name| literal(name)).collect::<Vec<_>>());
        let tables = serde_json::Value::from(ignored_tables.iter().map(|name| literal(name)).collect::<Vec<_>>());
        let text = format!("[ignore]\nschemas = {schemas}\ntables = {tables}\nprivileges = [\"*\"]\ndefault_privileges = [\"*\"]\n").replace('\u{7f}', "\\u007f");
        Ok(helper.write(PLANNER_SETTINGS, text.as_bytes()).await?)
    }
}

async fn prepare(target: Session<'_>, scratch: Session<'_>, owner: &str) -> Result<(), PostgresError> {
    let create = br#"\getenv owner_password PGPASSWORD
CREATE ROLE :"owner" LOGIN PASSWORD :'owner_password';
ALTER DATABASE :"database" OWNER TO :"owner";
ALTER DEFAULT PRIVILEGES FOR ROLE :"owner" REVOKE EXECUTE ON ROUTINES FROM PUBLIC;
"#;
    scratch.psql(create, &["-v", &format!("owner={owner}"), "-v", &format!("database={}", scratch.database)]).await?;
    let extensions = target.psql(include_bytes!("../schema/extensions.sql"), &[]).await?;
    let settings = target.psql(include_bytes!("../schema/settings.sql"), &[]).await?;
    scratch.psql(&[extensions, settings].concat(), &[]).await.map(drop)
}

fn transaction(files: &[(PathBuf, Vec<u8>)]) -> Result<Vec<u8>, PostgresError> {
    let fence = draw();
    let fence = fence.expose_secret();
    let text = |(file, bytes): &(PathBuf, Vec<u8>)| String::from_utf8(bytes.clone()).map_err(|source| PostgresError::refused(format_args!("SQL file `{}`", file.display()), source.utf8_error()));
    let texts = files.iter().map(text).collect::<Result<Vec<_>, _>>()?;
    Ok(format!("\\restrict {fence}\nBEGIN;\n{}\nCOMMIT;\n\\unrestrict {fence}\n", texts.join("\n")).into_bytes())
}

// --- [EXECUTION]

impl Server<'_> {
    pub(crate) async fn apply_schema<'credentials>(
        &self,
        change: &DatabaseChange,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
    ) -> Result<(), PostgresError> {
        let DatabaseChange::ApplySchema { database, roles, schema, digest, lock_timeout } = change else { return Ok(()) };
        let password = credential(&roles.owner).ok_or_else(|| PostgresError::refused(format_args!("role `{}`", roles.owner), "has no recorded password"))?;
        let name = self.container()?.name;
        let wait = format!("{}ms", milliseconds(*lock_timeout));
        let execute = async |helper: Helper<'_>, changes: &Changes| {
            let administrator = helper.administrator(name, database, self.endpoints.password);
            self.execute(Session { user: &roles.owner, password, ..administrator }, administrator, changes, &wait).await
        };
        match schema {
            Comparison::Planned(changes) if !changes.is_empty() => Box::pin(self.with_schema_client(async |helper| execute(helper, changes).await)).await?,
            Comparison::Planned(_) => (),
            Comparison::Deferred { files, allowed_hazards } =>
                Box::pin(self.with_schema_plan((database, &roles.owner), (files, allowed_hazards), async |helper, changes| execute(helper, &changes).await)).await?,
        }
        self.record_schema_digest(database, roles, digest).await
    }

    async fn execute(&self, owner: Session<'_>, administrator: Session<'_>, changes: &Changes, wait: &str) -> Result<(), PostgresError> {
        let mut completed = Vec::new();
        for SchemaPlan { schema, native, ignored_tables, .. } in changes.schemas.iter().filter(|plan| plan.is_executable()) {
            let applied = async {
                self.write_settings(owner.helper, ignored_tables).await?;
                owner.helper.write(PLAN, native).await?;
                owner.pgschema("apply", schema, &["--plan", PLAN, "--auto-approve", "--lock-timeout", wait], None).await
            };
            match applied.await {
                Ok(_) => completed.push(schema.clone()),
                Err(source) => return Err(PostgresError::SchemaApply { database: owner.database.to_owned(), schema: schema.clone(), completed, source: Box::new(source) }),
            }
        }
        let options = self.catalog(administrator).await?.option_changes(&changes.desired_options);
        if options.is_empty() {
            return Ok(());
        }
        owner.psql(format!("SET lock_timeout = '{wait}';\n{};\n", options.iter().format(";\n")).as_bytes(), &["-1"]).await.map(drop)
    }
}
