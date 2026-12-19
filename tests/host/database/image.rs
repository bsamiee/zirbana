use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::errors::Error;
use bollard::exec::{CreateExecOptions, StartExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, HostConfig};
use futures::TryStreamExt;
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::{Change, Docker, Gate, Project, Wanted, changed, labels};
use zirbana_document::postgres::{Extension, Installation, Setting};
use zirbana_document::{Category, Generated, Member, Name, Ready, ServiceMode, form};
use zirbana_image::{Image, acquire};

use crate::support::{Cleanup, local_docker, unique};

const PASSWORD: &str = "zirbana\"trial";

async fn ran(docker: &Docker, container: &str, command: &[impl AsRef<str>]) -> Result<(Option<i64>, String), Error> {
    let options = CreateExecOptions {
        cmd: Some(command.iter().map(|word| word.as_ref().to_owned()).collect()),
        env: Some(vec![format!("PGPASSWORD={PASSWORD}")]),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        ..CreateExecOptions::default()
    };
    let exec = docker.create_exec(container, options).await?;
    let said = match docker.start_exec(&exec.id, Some(StartExecOptions::default())).await? {
        StartExecResults::Attached { output, input: _ } => output.map_ok(|frame| String::from_utf8_lossy(&frame.into_bytes()).into_owned()).try_collect::<String>().await?,
        StartExecResults::Detached => String::new(),
    };
    Ok((docker.inspect_exec(&exec.id).await?.exit_code, said))
}

async fn psql(docker: &Docker, container: &str, database: &str, statements: &[&str]) -> Result<String, Error> {
    let command =
        iter::chain(["psql", "--username=postgres", "--dbname", database, "--no-align", "--tuples-only", "--set=ON_ERROR_STOP=1"], statements.iter().flat_map(|statement| ["--command", statement]));
    match ran(docker, container, &command.collect::<Vec<_>>()).await? {
        (Some(0), said) => Ok(said),
        (code, said) => Err(io::Error::other(format!("psql on {database} ended {code:?} for {statements:?}: {said}")).into()),
    }
}

#[tokio::test]
async fn every_catalog_extension_is_offered_and_can_be_created_in_one_database() -> Result<(), Error> {
    let docker = local_docker().await?;
    let extensions = BTreeSet::from(["postgis", "pg_stat_statements", "pg_squeeze", "pgactive", "pg_textsearch", "pg_cron", "pgaudit", "pg_net", "pg_tle", "pg_ivm", "vchord"].map(Extension::from));
    let installation = Installation::requested([("extensions", &extensions)]).map_err(io::Error::other)?;
    let wanted = Image::resolve(installation.image());
    let instance = unique("host-extensions").parse::<Name>().map_err(io::Error::other)?;
    let server = instance.to_string();
    let cleanup = Cleanup::containers(&docker, vec![server.clone()]);
    let trial = Project::Fixture { label: server.parse().map_err(io::Error::other)?, home: None, scope: None };
    let seen = async {
        acquire(&docker, &wanted).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|first, _| first)))?;
        let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
        let member = form(Category::RelationalDatabase, Member::Postgres).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
        let mut laid = member.services(&instance, ServiceMode::Deployed, &secrets).map_err(|missing| io::Error::other(format!("the form lacks {missing:?}")))?;
        let database = laid.first_mut();
        let startup = BTreeMap::from([("max_worker_processes".to_owned(), Setting::Integer(24))]);
        installation.configure(database, &startup).map_err(io::Error::other)?;
        let body = ContainerCreateBody {
            image: Some(wanted.name.clone()),
            cmd: Some(database.command.iter().cloned().collect()),
            env: Some(database.env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            user: database.user.map(str::to_owned),
            labels: Some(labels(&trial)),
            host_config: Some(HostConfig::default()),
            ..ContainerCreateBody::default()
        };
        let gate = match &database.ready {
            Ready::Probe { probe, within } => Some(Gate { probe: probe.clone(), within: *within }),
            Ready::Notify => None,
        };
        let made = Wanted { name: server.clone(), body, started: true, gate, image: wanted.selector(), uploads: database.uploads.clone() };
        Box::pin(changed(&docker, Change::Create(Box::new(made)))).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|first, _| first)))?;
        let offered = psql(&docker, &server, "postgres", &["select distinct name from pg_available_extension_versions"]).await?;
        let statements = offered.lines().map(|name| format!("create extension if not exists \"{}\" cascade", name.replace('"', "\"\""))).collect::<Vec<_>>();
        psql(&docker, &server, "postgres", &["create database extensions"]).await?;
        psql(&docker, &server, "extensions", &statements.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        let created = psql(&docker, &server, "extensions", &["select extname from pg_extension"]).await?;
        Ok::<_, Error>((offered, created))
    }
    .await;
    let cleaned = cleanup.closed().await;
    let (offered, created) = seen?;
    cleaned?;
    let bundled = BTreeSet::from(["h3", "pg_jsonschema", "hypopg", "pg_cron", "pg_hint_plan", "pg_ivm", "pg_partman", "pg_repack", "pg_textsearch", "pgaudit", "pgmq", "pgtap", "postgis", "vector"]);
    let offered = offered.lines().collect::<BTreeSet<_>>();
    assert!(bundled.is_subset(&offered), "the PostgreSQL image offers its bundled extensions");
    assert_eq!(created.lines().collect::<BTreeSet<_>>(), offered, "one database loads every offered extension together");
    Ok(())
}
