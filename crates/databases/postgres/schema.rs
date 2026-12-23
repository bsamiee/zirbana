use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};

use self::dependencies::SchemaCatalog;
use self::hazards::{Hazard, HazardKind, SchemaPlan};
use crate::connection::MAINTENANCE_SETTINGS;
use crate::errors::PostgresError;
use crate::tools::{ToolSession, Tools, decode};

// --- [MODULES] -------------------------------------------------------------------------

pub mod comparison;
pub mod definition;
pub mod dependencies;
pub mod hazards;

// --- [VALUES] --------------------------------------------------------------------------

const PLANNER_SETTINGS: &str = "pgschema.toml";
const PLAN: &str = "plan.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DefinitionError {
    #[error("database {database} requires approval of {}", hazards.iter().format(", "))]
    Hazards { database: String, hazards: NEVec<Hazard> },
    #[error("database {database} cannot change {}", dependents.iter().format_with(", ", |(object, schema), out| out(&format_args!("{object} while schema {schema} depends on it"))))]
    Dependents { database: String, dependents: NEVec<(String, String)> },
    #[error("database {database} changes mutually dependent schemas: {}", schemas.iter().format(", "))]
    Cycle { database: String, schemas: Vec<String> },
    #[error("database {database} declares reserved {}", schemas.iter().format(", "))]
    Reserved { database: String, schemas: NEVec<String> },
    #[error("database {database} declares unsupported {}", objects.iter().format(", "))]
    Unsupported { database: String, objects: NEVec<String> },
    #[error("SQL file `{}` is not UTF-8", file.display())]
    Encoding { file: PathBuf, source: core::str::Utf8Error },
    #[error("could not decode the answer of {tool}")]
    Decode { tool: &'static str, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("could not walk the folder `{}`", folder.display())]
    Folder { folder: PathBuf, source: walkdir::Error },
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    Deferred { files: Vec<(PathBuf, Vec<u8>)>, allowed_hazards: BTreeSet<HazardKind> },
    Planned(Vec<SchemaPlan>),
}

#[derive(Debug, thiserror::Error)]
#[error("could not apply schema {schema}{}", match completed.as_slice() {
    [] => String::new(),
    names => format!(" after applying {}", names.iter().format(", ")),
})]
pub struct InterruptedApply<E>
where E: core::error::Error + 'static
{
    pub schema: String,
    pub completed: Vec<String>,
    pub source: E,
}

#[derive(Debug, Clone, Copy)]
pub struct PlanRequest<'request> {
    pub owner: &'request str,
    pub files: &'request [(PathBuf, Vec<u8>)],
    pub allowed_hazards: &'request BTreeSet<HazardKind>,
    pub reserved_schemas: &'request [&'request str],
    pub fence: &'request SecretString,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub async fn plan<T: Tools>(target: ToolSession<'_, T>, scratch: ToolSession<'_, T>, request: PlanRequest<'_>) -> Result<Vec<SchemaPlan>, T::Failure> {
    let PlanRequest { owner, files, allowed_hazards, reserved_schemas, fence } = request;
    let failed = |source: DefinitionError| T::Failure::from(PostgresError::from(source));
    let live = catalog(target, reserved_schemas).await?;
    prepare(target, scratch, owner).await?;
    let settings = MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
    let sql = transaction(files, fence).map_err(failed)?;
    ToolSession { user: owner, settings: &settings, ..scratch }.psql(&sql, &[]).await?;
    let desired = catalog(scratch, reserved_schemas).await?;
    let database = || target.database.to_owned();
    NEVec::try_from_vec(desired.reserved.clone()).map_or(Ok(()), |schemas| Err(failed(DefinitionError::Reserved { database: database(), schemas })))?;
    NEVec::try_from_vec(desired.unsupported.clone()).map_or(Ok(()), |objects| Err(failed(DefinitionError::Unsupported { database: database(), objects })))?;
    write_settings(target.tools, reserved_schemas).await?;
    let port = scratch.port.to_string();
    let options = [
        "--plan-db-state",
        "--plan-host",
        scratch.host,
        "--plan-port",
        &port,
        "--plan-db",
        scratch.database,
        "--plan-user",
        scratch.user,
        "--plan-sslmode",
        "disable",
        "--output-json",
        "stdout",
        "--no-color",
    ];
    let mut plans = BTreeMap::new();
    for name in live.names.union(&desired.names) {
        let native = target.pgschema("plan", name, &options, Some(scratch.password)).await?;
        let plan = SchemaPlan::decode(name.clone(), native).map_err(|source| failed(DefinitionError::Decode { tool: "pgschema", source }))?;
        plans.extend(plan.map(|plan| (name.as_str(), plan)));
    }
    live.order(&desired, target.database, plans, allowed_hazards).map_err(failed)
}

async fn catalog<T: Tools>(session: ToolSession<'_, T>, reserved_schemas: &[&str]) -> Result<SchemaCatalog, T::Failure> {
    let reserved = format!("reserved={}", serde_json::Value::from(reserved_schemas));
    let answer = session.psql(include_bytes!("schema/dependencies.sql"), &["-v", &reserved]).await?;
    decode(&answer).map_err(|source| PostgresError::from(DefinitionError::Decode { tool: "psql", source }).into())
}

async fn prepare<T: Tools>(target: ToolSession<'_, T>, scratch: ToolSession<'_, T>, owner: &str) -> Result<(), T::Failure> {
    let role = format!("\"{}\"", owner.replace('"', "\"\""));
    let database = format!("\"{}\"", scratch.database.replace('"', "\"\""));
    let password = scratch.password.expose_secret().replace('\'', "''");
    let create = format!(
        "CREATE ROLE {role} LOGIN PASSWORD '{password}'; ALTER DATABASE {database} OWNER TO {role}; \
         ALTER DEFAULT PRIVILEGES FOR ROLE {role} REVOKE EXECUTE ON ROUTINES FROM PUBLIC;"
    );
    scratch.psql(create.as_bytes(), &[]).await?;
    let extensions = target.psql(include_bytes!("schema/extensions.sql"), &[]).await?;
    let settings = target.psql(include_bytes!("schema/settings.sql"), &[]).await?;
    let copied = [extensions, settings].concat();
    if !copied.is_empty() {
        scratch.psql(&copied, &[]).await?;
    }
    Ok(())
}

fn transaction(files: &[(PathBuf, Vec<u8>)], fence: &SecretString) -> Result<Vec<u8>, DefinitionError> {
    let fence = fence.expose_secret();
    let texts = files.iter().map(|(file, bytes)| core::str::from_utf8(bytes).map_err(|source| DefinitionError::Encoding { file: file.clone(), source })).collect::<Result<Vec<_>, _>>()?;
    Ok(format!("\\restrict {fence}\nBEGIN;\n{}\nCOMMIT;\n\\unrestrict {fence}\n", texts.join("\n")).into_bytes())
}

async fn write_settings<T: Tools>(tools: &T, reserved_schemas: &[&str]) -> Result<(), T::Failure> {
    let schemas = serde_json::Value::from(reserved_schemas);
    tools.write(PLANNER_SETTINGS, format!("[ignore]\nschemas = {schemas}\nprivileges = [\"*\"]\ndefault_privileges = [\"*\"]\n").as_bytes()).await
}

// --- [EXECUTION]

pub async fn apply<T: Tools>(target: ToolSession<'_, T>, plans: &[SchemaPlan], reserved_schemas: &[&str]) -> Result<(), InterruptedApply<T::Failure>>
where T::Failure: core::error::Error + 'static {
    let executable = || plans.iter().filter(|plan| plan.is_executable());
    for (index, plan) in executable().enumerate() {
        let applied = async {
            write_settings(target.tools, reserved_schemas).await?;
            let native = plan.executable(target.lock_timeout).map_err(|source| PostgresError::from(DefinitionError::Decode { tool: "pgschema", source }))?;
            target.tools.write(PLAN, &native).await?;
            let wait = format!("{}ms", target.lock_timeout.as_millis());
            target.pgschema("apply", &plan.schema, &["--plan", PLAN, "--auto-approve", "--lock-timeout", &wait], None).await
        };
        applied.await.map_err(|source| InterruptedApply { schema: plan.schema.clone(), completed: executable().take(index).map(|prior| prior.schema.clone()).collect(), source })?;
    }
    Ok(())
}
