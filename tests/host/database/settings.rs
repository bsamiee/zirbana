use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::process::Stdio;

use nonempty_collections::NEVec;
use secrecy::SecretString;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use zirbana_postgres::configuration::SettingsFile;
use zirbana_postgres::databases::ApplyError;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::tools::{ToolSession, Tools};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Endpoints, PostgresError, Server, ServerSpec};

use super::worker::{Failed, PASSWORD, on};
use crate::support::endpoint::docker_host;

// --- [VALUES] --------------------------------------------------------------------------

const FILE: SettingsFile<'static> = SettingsFile { revision_setting: "platform.revision" };

// --- [FIXTURES] ------------------------------------------------------------------------

struct Container<'name>(&'name str);

impl Tools for Container<'_> {
    type Failure = PostgresError;

    async fn run(&self, program: &str, arguments: Vec<String>, environment: Vec<String>, input: Option<&[u8]>) -> Result<Vec<u8>, PostgresError> {
        let variables = environment.into_iter().flat_map(|variable| ["--env".to_owned(), variable]);
        let mut child = Command::new("docker")
            .env("DOCKER_HOST", docker_host()?)
            .args(["exec", "--interactive"])
            .args(variables)
            .args([self.0, program])
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or_else(|| io::Error::other("missing child stdin"))?;
        stdin.write_all(input.unwrap_or_default()).await?;
        drop(stdin);
        let output = child.wait_with_output().await?;
        output.status.success().then_some(output.stdout).ok_or_else(|| io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()).into())
    }

    async fn read(&self, file: &str) -> Result<Option<Vec<u8>>, PostgresError> { self.run("cat", vec![file.to_owned()], Vec::new(), None).await.map(Some) }

    async fn write(&self, file: &str, bytes: &[u8]) -> Result<(), PostgresError> { self.run("tee", vec![file.to_owned()], Vec::new(), Some(bytes)).await.map(drop) }
}

fn owned(settings: &[(&str, &str)]) -> BTreeMap<String, String> { settings.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_server_configuration_tells_restarts_from_reloads_and_refuses_what_it_cannot_hold() -> Result<(), Failed> {
    on("settings", async |server| {
        let (tools, password) = (Container(&server.container), SecretString::from(PASSWORD));
        let session = ToolSession::administrator(&tools, "127.0.0.1", 5432, "postgres", &password);
        let path = session.psql(b"SHOW config_file", &[]).await?;
        let path = String::from_utf8_lossy(path.trim_ascii()).into_owned();
        let applied = owned(&[("log_min_duration_statement", "500ms"), ("log_disconnections", "off"), ("log_lock_waits", "on")]);
        let inherited = format!("{path}.inherited");
        tools.write(&inherited, &tools.read(&path).await?.unwrap_or_default()).await?;
        tools.write(&path, &FILE.render(&inherited, &applied)).await?;
        assert!(!FILE.is_loaded(session).await?);
        FILE.reload(session, Duration::from_secs(20)).await?;
        let kept = FILE.plan(session, &applied, None).await?;
        assert!(kept.loaded && [&kept.reload, &kept.restart, &kept.reconnect].iter().all(|names| names.is_empty()), "{kept:?}");
        let wanted = owned(&[("max_connections", "220"), ("log_min_duration_statement", "250ms"), ("log_disconnections", "on")]);
        let changes = FILE.plan(session, &wanted, None).await?;
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(
            (changes.reload, changes.restart, changes.reconnect),
            (names(&["log_disconnections", "log_lock_waits", "log_min_duration_statement"]), names(&["max_connections"]), names(&["log_disconnections"]))
        );
        session.psql(b"ALTER SYSTEM SET max_connections = 90", &[]).await?;
        let refused = FILE.plan(session, &owned(&[("block_size", "4096"), ("max_connections", "220"), ("nonexistent_setting", "on")]), Some(1)).await;
        assert_matches!(refused, Err(PostgresError::Refused { reason, .. })
            if ["recorded cluster 1", "overrides max_connections", "cannot configure block_size, nonexistent_setting"].iter().all(|part| reason.contains(part)));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_database_takes_its_extensions_with_their_dependencies_and_its_settings_as_the_server_reads_them() -> Result<(), Failed> {
    on("extensions", async |server| {
        let password = SecretString::from(PASSWORD);
        let endpoints = Endpoints { server: NonZero::new(server.port).ok_or_else(|| io::Error::other("no published port"))?, password: &password, .. };
        let administered = Server { endpoints, owner: "trial", reserved_schemas: &[], concurrency: const { NonZero::new(2).unwrap() } };
        let roles = RoleNames { writer: "maps".to_owned(), reader: "maps_read".to_owned(), owner: "maps_owner".to_owned(), additional: Vec::new() };
        let credentials = roles.runtime().into_iter().map(|role| (role.to_owned(), &password)).collect::<BTreeMap<_, _>>();
        let failed = |errors: NEVec<PostgresError>| io::Error::other(format!("{errors:?}"));
        let converge = async |extensions: &BTreeMap<String, Option<String>>, settings: &BTreeMap<String, String>| {
            let databases = [DatabaseSpec { name: "maps", roles: &roles, extensions, settings, schema: None, replicas: 1, .. }];
            let spec = ServerSpec { databases: &databases, logins: &[], recorded: const { &BTreeMap::new() }, .. };
            let observed = administered.observe(&spec, &credentials).await.map_err(failed)?;
            let plan = spec.plan(&observed, administered.concurrency).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
            let outcomes = administered.apply(&plan.changes, &|_| Some(&password)).await;
            let failures = outcomes.into_values().filter_map(|outcome| outcome.failure).map(|failure| match failure {
                ApplyError::Failed(error) => Report::new(error).to_string(),
                ApplyError::Blocked { role } => role,
            });
            let failures = failures.collect::<Vec<_>>();
            assert!(failures.is_empty(), "{failures:?}");
            Ok::<_, io::Error>((observed, plan))
        };
        let extensions = BTreeMap::from([("citext".to_owned(), Some("1.6".to_owned())), ("earthdistance".to_owned(), None), ("vector".to_owned(), None)]);
        let settings = owned(&[("Statement_Timeout", "0.5min"), ("search_path", "public, \"Tiles\""), ("hnsw.ef_search", "80"), ("temp_file_limit", "15MB")]);
        let (observed, _) = converge(&extensions, &settings).await?;
        let proposed = observed.extension_changes.get("maps").into_iter().flatten().map(|change| (change.name.as_str(), change.dependency)).collect::<Vec<_>>();
        assert_eq!(proposed, [("cube", true), ("citext", false), ("earthdistance", false), ("vector", false)]);
        let mut reader = endpoints.connect("maps").await?;
        let held = sqlx::query_scalar::<_, Vec<String>>(
            "SELECT array(SELECT unnest(setconfig) FROM pg_db_role_setting WHERE setrole = 0 AND setdatabase = (SELECT oid FROM pg_database WHERE datname = 'maps') ORDER BY 1)",
        );
        assert_eq!(held.fetch_one(&mut reader).await?, ["hnsw.ef_search=80", "search_path=public, \"Tiles\"", "statement_timeout=30s", "temp_file_limit=15MB"]);
        let (_, again) = converge(&extensions, &settings).await?;
        assert_eq!(again.changes, []);

        let unpinned = BTreeMap::from([("citext".to_owned(), None)]);
        let (_, updated) = converge(&unpinned, &BTreeMap::new()).await?;
        assert_matches!(updated.changes.as_slice(), [DatabaseChange::UpdateExtensions { .. }, DatabaseChange::Configure { .. }, DatabaseChange::GrantPrivileges { .. }]);
        let current = "SELECT extversion = default_version FROM pg_extension JOIN pg_available_extensions ON name = extname WHERE extname = 'citext'";
        assert!(sqlx::query_scalar::<_, bool>(current).fetch_one(&mut reader).await?);

        let refused = async |stated: &BTreeMap<String, Option<String>>, parameters: &BTreeMap<String, String>| {
            let databases = [DatabaseSpec { name: "maps", roles: &roles, extensions: stated, settings: parameters, schema: None, replicas: 1, .. }];
            let spec = ServerSpec { databases: &databases, logins: &[], recorded: const { &BTreeMap::new() }, .. };
            administered.observe(&spec, &credentials).await.err().map(|errors| errors.iter().map(|error| Report::new(error).to_string()).collect::<Vec<_>>().join("; "))
        };
        let missing =
            refused(&BTreeMap::from([("absent".to_owned(), None), ("citext".to_owned(), Some("0.1".to_owned()))]), &owned(&[("role", "postgres"), ("transaction_isolation", "serializable")]))
                .await
                .unwrap_or_default();
        assert!(["extension absent is unavailable", "extension citext has no update path", "cannot hold settings role, transaction_isolation"].iter().all(|part| missing.contains(part)), "{missing}");
        let invalid = refused(&unpinned, &owned(&[("hnsw.ef_search", "many")])).await.unwrap_or_default();
        assert!(invalid.contains("hnsw.ef_search"), "{invalid}");
        Ok(())
    })
    .await
}
