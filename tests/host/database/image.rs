use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use secrecy::{ExposeSecret, SecretString};
use zirbana::names::Name;
use zirbana::resource::postgres::{Extension, Setting};
use zirbana::service::ServiceKind;
use zirbana_deployment::containers::{pinned, readiness};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_deployment::services::definitions::{self, ServiceMode};
use zirbana_docker::projects::plan::Change;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Docker, ImageReference, Project};
use zirbana_placement::catalog::postgres::installation::Installation;
use zirbana_placement::catalog::{Generated, Member};

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

const PASSWORD: &str = "zirbana\"trial";

async fn psql(docker: &Docker, container: &str, database: &str, statements: &[&str]) -> Result<String, Box<dyn Error>> {
    let command = iter::chain(["psql", "-XqAt", "--username=postgres", "--dbname", database, "--set=ON_ERROR_STOP=1"], statements.iter().flat_map(|statement| ["--command", statement]));
    let exec = ExecConfig { cmd: Some(command.map(str::to_owned).collect()), env: Some(vec![format!("PGPASSWORD={PASSWORD}")]), ..ExecConfig::default() };
    Ok(String::from_utf8(docker.output(container, exec).await?)?)
}

#[tokio::test]
async fn the_spatial_image_installs_the_offered_extensions_and_runs_native_queries() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let extensions = BTreeSet::from(["postgis", "pg_stat_statements", "pg_squeeze", "pgactive", "pg_textsearch", "pg_cron", "pgaudit", "pg_net", "pg_tle", "pg_ivm", "vchord"].map(Extension::from));
    let installation = Installation::requested([("extensions", &extensions)]).map_err(io::Error::other)?;
    let image = pinned(&installation.image());
    let instance = unique("host-extensions").parse::<Name>().map_err(io::Error::other)?;
    let server = instance.to_string();
    let cleanup = Cleanup::containers(&docker, vec![server.clone()]);
    let project = Project::new(NAMESPACE, server.clone());
    let seen = async {
        docker.acquire(&image, None).await?;
        let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
        let mut laid = definitions::services((ServiceKind::RelationalDatabase, Member::Postgres), &instance, ServiceMode::Deployed, &secrets)
            .map_err(|missing| io::Error::other(format!("no secret {missing:?}")))?
            .ok_or_else(|| io::Error::other("no service definition of PostgreSQL"))?;
        let database = laid.first_mut();
        let startup = BTreeMap::from([("max_worker_processes".to_owned(), Setting::Integer(24))]);
        definitions::postgres::configure(database, &installation, &startup).map_err(io::Error::other)?;
        let body = ContainerCreateBody {
            cmd: Some(database.command.iter().cloned().collect()),
            env: Some(database.env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            user: database.user.map(str::to_owned),
            host_config: Some(HostConfig::default()),
            ..ContainerCreateBody::default()
        };
        let probe = readiness(&database.ready).ok_or_else(|| io::Error::other("PostgreSQL states no readiness probe"))?;
        let uploads = database.uploads.clone();
        let spec = ContainerSpec { project: project.clone(), name: server.clone(), identity: format!("instance:{instance}"), image: ImageReference::from(&image), body, probe, uploads, .. };
        Box::pin(docker.apply_change(&project, Change::Create(Box::new(spec)), Retention::Remove)).await.map_err(|failures| io::Error::other(format!("{failures:?}")))?;
        let offered = psql(&docker, &server, "postgres", &["SELECT name, default_version FROM pg_available_extensions ORDER BY name"]).await?;
        let names = offered
            .lines()
            .map(|row| row.split_once('|').map(|(name, _)| name.to_owned()).ok_or_else(|| io::Error::other(format!("no extension version in {row:?}"))))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let statements = names.iter().map(|name| format!("CREATE EXTENSION IF NOT EXISTS \"{}\" CASCADE", name.replace('"', "\"\""))).collect::<Vec<_>>();
        psql(&docker, &server, "postgres", &["CREATE DATABASE extensions TEMPLATE template0"]).await?;
        psql(&docker, &server, "extensions", &statements.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        let created = psql(&docker, &server, "extensions", &["SELECT extname, extversion FROM pg_extension ORDER BY extname"]).await?;
        let evidence = psql(
            &docker,
            &server,
            "extensions",
            &[
                "SELECT current_setting('server_version_num')::int / 10000, ST_Distance(ST_MakePoint(1,2), ST_MakePoint(4,6)), '[2,3]'::vector <-> '[2,10]'::vector",
                "SELECT count(*) FROM pg_stat_statements WHERE query LIKE '%ST_Distance%'",
            ],
        )
        .await?;
        Ok::<_, Box<dyn Error>>((offered, created, evidence))
    }
    .await;
    let cleaned = cleanup.closed().await;
    let (offered, created, evidence) = seen?;
    cleaned?;
    assert_eq!(created, offered, "one database loads every offered extension at its advertised default version");
    assert_eq!(evidence.lines().collect::<Vec<_>>(), ["19|5|7", "1"]);
    Ok(())
}
