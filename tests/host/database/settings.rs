use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::sync::{Mutex, PoisonError};

use secrecy::SecretString;
use sqlx::{Connection, PgConnection};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_postgres::configuration::SettingsFile;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Endpoints, PostgresError, Server, ServerSpec};

use super::worker::{Failed, PASSWORD, on};
use crate::support::endpoint::local_docker;

// --- [VALUES] --------------------------------------------------------------------------

const FILE: SettingsFile<'static> = SettingsFile { revision_setting: "platform.revision" };

// --- [FIXTURES] ------------------------------------------------------------------------

fn owned(settings: &[(&str, &str)]) -> BTreeMap<String, String> { settings.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_server_configuration_tells_restarts_from_reloads_and_refuses_what_it_cannot_hold() -> Result<(), Failed> {
    on("settings", async |server| {
        let password = SecretString::from(PASSWORD);
        let endpoints = Endpoints { server: NonZero::new(server.port).ok_or_else(|| io::Error::other("no published port"))?, password: &password, .. };
        let mut session = PgConnection::connect_with(&endpoints.options("postgres")?).await?;
        let path = sqlx::query_scalar::<_, String>("SHOW config_file").fetch_one(&mut session).await?;
        let applied = owned(&[("log_min_duration_statement", "500ms"), ("log_disconnections", "off"), ("log_lock_waits", "on")]);
        let docker = local_docker().await?;
        let held = docker.read_file(&server.container, &path, Limits { .. }).await?.unwrap_or_default();
        let inherited = format!("{path}.inherited");
        for (file, content) in [(&inherited, held), (&path, FILE.render(&inherited, &applied))] {
            docker.replace_file(&NAMESPACE, &server.container, Upload { path: file.to_owned(), uid: 999, gid: 999, bytes: content.into(), .. }).await?;
        }
        assert!(!FILE.is_loaded(&mut session).await?);
        FILE.reload(&mut session, Duration::from_secs(20)).await?;
        let kept = FILE.plan(&mut session, &applied, None).await?;
        assert!(kept.loaded && [&kept.reload, &kept.restart, &kept.reconnect].iter().all(|names| names.is_empty()), "{kept:?}");
        let wanted = owned(&[("max_connections", "220"), ("log_min_duration_statement", "250ms"), ("log_disconnections", "on")]);
        let changes = FILE.plan(&mut session, &wanted, None).await?;
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(
            (changes.reload, changes.restart, changes.reconnect),
            (names(&["log_disconnections", "log_lock_waits", "log_min_duration_statement"]), names(&["max_connections"]), names(&["log_disconnections"]))
        );
        sqlx::raw_sql("ALTER SYSTEM SET max_connections = 90").execute(&mut session).await?;
        let unusable = owned(&[("block_size", "4096"), ("max_connections", "220"), ("nonexistent_setting", "on")]);
        assert_matches!(FILE.plan(&mut session, &unusable, Some(1)).await, Err(PostgresError::ClusterMismatch { expected: 1, .. }));
        let refused = FILE.plan(&mut session, &unusable, None).await;
        assert_matches!(refused, Err(PostgresError::Refused { reason, .. })
            if ["overrides max_connections", "cannot configure block_size, nonexistent_setting"].iter().all(|part| reason.contains(part)));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_database_takes_its_extensions_with_their_dependencies_and_its_settings_as_the_server_reads_them() -> Result<(), Failed> {
    Box::pin(on("extensions", async |server| {
        let password = SecretString::from(PASSWORD);
        let endpoints = Endpoints { server: NonZero::new(server.port).ok_or_else(|| io::Error::other("no published port"))?, password: &password, .. };
        let administered = Server { endpoints, owner: "trial", reserved_schemas: &[], concurrency: const { NonZero::new(2).unwrap() }, .. };
        let roles = RoleNames { writer: "maps".to_owned(), reader: "maps_read".to_owned(), owner: "maps_owner".to_owned(), additional: Vec::new() };
        let credentials = roles.runtime().into_iter().map(|role| (role.to_owned(), &password)).collect::<BTreeMap<_, _>>();
        let converge = async |extensions: &BTreeMap<String, Option<String>>, settings: &BTreeMap<String, String>| {
            let databases = [DatabaseSpec { name: "maps", roles: &roles, extensions, settings, schema: None, replicas: 1, .. }];
            let spec = ServerSpec { databases: &databases, logins: &[], recorded: const { &BTreeMap::new() } };
            let (observed, unread) = administered.observe(&spec, &credentials).await.map_err(io::Error::other)?;
            let (plan, refusals) = spec.plan(&observed, administered.concurrency);
            let failures = Mutex::new(Vec::new());
            let settled = async |_: &str, result: Result<(), PostgresError>| failures.lock().unwrap_or_else(PoisonError::into_inner).extend(result.err());
            let left = administered.apply::<PostgresError>(&plan, &BTreeSet::new(), &|_| Some(&password), async |_, _| Ok(()), settled).await;
            let failures = failures.into_inner().unwrap_or_else(PoisonError::into_inner);
            assert!(unread.is_empty() && refusals.is_empty() && left.is_empty() && failures.is_empty(), "{unread:?} {refusals:?} {left:?} {failures:?}");
            Ok::<_, io::Error>((observed, plan))
        };
        let extensions = BTreeMap::from([("citext".to_owned(), Some("1.6".to_owned())), ("earthdistance".to_owned(), None), ("vector".to_owned(), None)]);
        let settings = owned(&[("Statement_Timeout", "0.5min"), ("search_path", "public, \"Tiles\""), ("hnsw.ef_search", "80"), ("temp_file_limit", "15MB")]);
        let (observed, _) = converge(&extensions, &settings).await?;
        let proposed = observed.extension_changes.get("maps").into_iter().flatten().map(|change| (change.name.as_str(), change.dependency)).collect::<Vec<_>>();
        assert_eq!(proposed, [("cube", true), ("citext", false), ("earthdistance", false), ("vector", false)]);
        let mut reader = PgConnection::connect_with(&endpoints.options("maps")?).await?;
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
            let spec = ServerSpec { databases: &databases, logins: &[], recorded: const { &BTreeMap::new() } };
            administered.observe(&spec, &credentials).await.ok()?.1.remove("maps").map(|error| Report::new(error).to_string())
        };
        let missing =
            refused(&BTreeMap::from([("absent".to_owned(), None), ("citext".to_owned(), Some("0.1".to_owned()))]), &owned(&[("role", "postgres"), ("transaction_isolation", "serializable")]))
                .await
                .unwrap_or_default();
        assert!(["extension absent is unavailable", "extension citext has no update path", "cannot hold settings role, transaction_isolation"].iter().all(|part| missing.contains(part)), "{missing}");
        let invalid = refused(&unpinned, &owned(&[("hnsw.ef_search", "many")])).await.unwrap_or_default();
        assert!(invalid.contains("hnsw.ef_search"), "{invalid}");
        Ok(())
    }))
    .await
}
