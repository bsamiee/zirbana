use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::Docker;
use bollard::errors::Error;
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::{LogsOptions, RemoveContainerOptions, RemoveImageOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::{IntoNonEmptyIterator as _, NonEmptyIterator as _};
use secrecy::{ExposeSecret as _, SecretString};
use strum::VariantArray as _;
use tokio::time::{self, Instant};
use zirbana_docker::{Change, Project, Wanted, changed, labels, network, reached};
use zirbana_document::postgres::Extension;
use zirbana_document::{Category, Generated, Member, Name, Probe, Ready, Service, ServiceMode, form};
use zirbana_image::{Image, acquire};

use crate::endpoint::guested;

#[path = "support/endpoint.rs"]
mod endpoint;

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
    let said = match docker.start_exec(&exec.id, None).await? {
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

async fn served<T>(case: &str, fronted: bool, run: impl AsyncFnOnce(&Docker, &str, &str) -> Result<T, Error>) -> Result<T, Error> {
    let docker = reached(&guested().await?).map_err(io::Error::other)?;
    let wanted = Image::resolve(Member::Postgres);
    let instance = format!("zirbana-trial-image-{case}").parse::<Name>().map_err(io::Error::other)?;
    let (server, pooler) = (instance.to_string(), format!("{instance}-pooler"));
    let trial = Project::Fixture { label: server.parse().map_err(io::Error::other)?, own: None };
    let bridge = network(&trial);
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let gone = |result| match result {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    };
    let swept = async || {
        stream::iter([&server, &pooler]).then(async |container| gone(docker.remove_container(container, forced()).await)).try_collect::<()>().await?;
        gone(docker.remove_network(&bridge.name).await)
    };
    let started = async |name: &str, container: &Service| {
        let body = ContainerCreateBody {
            image: Some(wanted.name.clone()),
            cmd: Some(container.command.iter().cloned().collect()),
            env: Some(container.env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            user: container.user.map(str::to_owned),
            labels: Some(labels(&trial)),
            host_config: Some(HostConfig { network_mode: Some(bridge.name.clone()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let made = Wanted { name: name.to_owned(), body, started: false, gate: None, image: wanted.selector(), uploads: container.uploads.clone() };
        Box::pin(changed(&docker, Change::Create(made))).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
        docker.start_container(name, None).await
    };
    let settled = async |ready: &Ready<NonZero<u16>>| -> Result<(), Error> {
        let (command, within) = match ready {
            Ready::Probe { probe: Probe::Exec(exec), within } => Ok((exec.iter().cloned().collect::<Vec<_>>(), Duration::from(*within))),
            Ready::Probe { probe: Probe::Tcp(tcp), within } => Ok((vec!["pg_isready".to_owned(), format!("--host={pooler}"), format!("--port={tcp}")], Duration::from(*within))),
            Ready::Notify | Ready::Probe { probe: Probe::Http(_), within: _ } => Err(io::Error::other("the catalog states a probe the image holds no program for")),
        }?;
        let deadline = Instant::now() + within;
        let tries = stream::repeat(()).filter_map(async |()| match ran(&docker, &server, &command).await {
            Ok((Some(0), _)) => Some(Ok(())),
            Ok((code, said)) if Instant::now() > deadline => Some(Err(io::Error::other(format!("`{}` in {server} still ended {code:?} after {within:?}: {said}", command.join(" "))).into())),
            Ok(_) => {
                time::sleep(Duration::from_millis(200)).await;
                None
            }
            Err(error) => Some(Err(error)),
        });
        match core::pin::pin!(tries).select_next_some().await {
            Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => {
                let options = LogsOptions { stdout: true, stderr: true, tail: "12".to_owned(), ..LogsOptions::default() };
                let said = docker.logs(&server, Some(options)).map_ok(|line| line.to_string()).try_collect::<String>().await?;
                Err(io::Error::other(format!("{server} ended, its last lines: {said}")).into())
            }
            result => result,
        }
    };
    swept().await?;
    let outcome = async {
        acquire(&docker, &wanted).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
        docker.create_network(bridge.clone()).await?;
        let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
        let member = form(Category::RelationalDatabase, Member::Postgres).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
        let laid = member.services(&instance, ServiceMode::Deployed, &secrets).map_err(|missing| io::Error::other(format!("the form lacks {missing:?}")))?;
        let (database, pool) = (laid.first(), laid.get(1));
        started(&server, database).await?;
        settled(&database.ready).await?;
        futures::future::OptionFuture::from(pool.filter(|_| fronted).map(async |service| {
            started(&pooler, service).await?;
            settled(&service.ready).await
        }))
        .await
        .transpose()?;
        run(&docker, &server, &pooler).await
    }
    .await;
    let removed = swept().await;
    let untagged = docker.remove_image(&wanted.name, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await;
    let outcome = outcome?;
    removed?;
    untagged?;
    Ok(outcome)
}

#[tokio::test]
async fn the_image_offers_the_extensions_the_catalog_lists() -> Result<(), Error> {
    let offered = served("offered", false, async |docker, server, _| psql(docker, server, "postgres", &["select distinct name from pg_available_extension_versions"]).await).await?;
    let (offered, listed) = (offered.lines().collect::<BTreeSet<_>>(), Extension::VARIANTS.iter().map(<&'static str>::from).collect::<BTreeSet<_>>());
    assert_eq!(
        (&offered - &listed, &listed - &offered),
        (BTreeSet::new(), BTreeSet::new()),
        "the image offers each name the catalog lists and no other, read as (offered and unlisted, listed and not offered)"
    );
    Ok(())
}

#[tokio::test]
async fn every_listed_extension_is_created_in_one_database() -> Result<(), Error> {
    let statements = Extension::VARIANTS.iter().map(|name| format!("create extension if not exists \"{name}\" cascade")).collect::<Vec<_>>();
    let created = served("created", false, async |docker, server, _| {
        psql(docker, server, "postgres", &["create database extensions"]).await?;
        psql(docker, server, "extensions", &statements.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        psql(docker, server, "extensions", &["select extname from pg_extension"]).await
    })
    .await?;
    assert_eq!(created.lines().collect::<BTreeSet<_>>(), Extension::VARIANTS.iter().map(<&'static str>::from).collect::<BTreeSet<_>>(), "one database holds every extension the catalog lists");
    Ok(())
}
