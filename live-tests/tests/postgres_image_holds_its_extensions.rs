use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use bollard::Docker;
use bollard::errors::Error;
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, HostConfig, NetworkCreateRequest};
use bollard::query_parameters::{LogsOptions, RemoveContainerOptions, RemoveImageOptions};
use futures::TryStreamExt as _;
use nonempty_collections::{IntoNonEmptyIterator as _, NonEmptyIterator as _};
use secrecy::{ExposeSecret as _, SecretString};
use strum::VariantArray as _;
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_catalog::{Extension, Machine, Member, Unit, Use, form};
use zirbana_drivers::docker::{changed, daemon, reached};
use zirbana_planner::docker::{Change, Wanted, image};
use zirbana_types::{Category, Generated, Name, Probe, Ready};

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
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    let docker = reached(Path::new(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?)).map_err(io::Error::other)?;
    let wanted = image(Member::Postgres, &daemon(&docker).await.map_err(io::Error::other)?).map_err(io::Error::other)?;
    let instance = format!("zirbana-trial-image-{case}").parse::<Name>().map_err(io::Error::other)?;
    let (server, pooler) = (instance.to_string(), format!("{instance}-pooler"));
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let swept = async || {
        for container in [&server, &pooler] {
            match docker.remove_container(container, forced()).await {
                Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
                Err(error) => return Err(error),
            }
        }
        match docker.remove_network(&server).await {
            Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    };
    let started = async |name: &str, container: &Unit| {
        let body = ContainerCreateBody {
            image: Some(wanted.name.clone()),
            cmd: Some(container.command.iter().cloned().collect()),
            env: Some(container.env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            user: container.user.map(str::to_owned),
            host_config: Some(HostConfig { network_mode: Some(server.clone()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let made = Wanted { name: name.to_owned(), body, started: false, gate: None, image: wanted.clone(), uploads: container.uploads.clone() };
        Box::pin(changed(&docker, Change::Create(made))).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
        docker.start_container(name, None).await
    };
    let settled = async |ready: &Ready<NonZero<u16>>| -> Result<(), Error> {
        let (command, within) = match ready {
            Ready::Probe { probe: Probe::Exec(exec), within } => (exec.iter().cloned().collect::<Vec<_>>(), Duration::from(*within)),
            Ready::Probe { probe: Probe::Tcp(tcp), within } => (vec!["pg_isready".to_owned(), format!("--host={pooler}"), format!("--port={tcp}")], Duration::from(*within)),
            Ready::Notify | Ready::Probe { probe: Probe::Http(_), within: _ } => return Err(io::Error::other("the catalog states a probe the image holds no program for").into()),
        };
        let deadline = Instant::now() + within;
        loop {
            let tried = ran(&docker, &server, &command).await;
            if matches!(tried, Err(Error::DockerResponseServerError { status_code: 409, message: _ })) {
                let options = LogsOptions { stdout: true, stderr: true, tail: "12".to_owned(), ..LogsOptions::default() };
                let said = docker.logs(&server, Some(options)).map_ok(|line| line.to_string()).try_collect::<String>().await?;
                return Err(io::Error::other(format!("{server} ended, its last lines: {said}")).into());
            }
            match tried? {
                (Some(0), _) => return Ok(()),
                (code, said) if Instant::now() > deadline => return Err(io::Error::other(format!("`{}` in {server} still ended {code:?} after {within:?}: {said}", command.join(" "))).into()),
                (_, _) => time::sleep(Duration::from_millis(200)).await,
            }
        }
    };
    swept().await?;
    let outcome = async {
        Box::pin(changed(&docker, Change::Pull(wanted.clone()))).await.map_err(|failures| io::Error::other(failures.into_nonempty_iter().reduce(|_, last| last)))?;
        docker.create_network(NetworkCreateRequest { name: server.clone(), ..NetworkCreateRequest::default() }).await?;
        let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
        let member = form(Category::RelationalDatabase, Member::Postgres).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
        let Machine { units: laid } = member.machine(&instance, Use::Deployed, &secrets).map_err(|missing| io::Error::other(format!("the form lacks {missing:?}")))?;
        let (database, pool) = (laid.first(), laid.get(1));
        started(&server, database).await?;
        settled(&database.ready).await?;
        if let Some(pool) = pool.filter(|_| fronted) {
            started(&pooler, pool).await?;
            settled(&pool.ready).await?;
        }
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

#[tokio::test]
async fn pgbouncer_takes_a_client_to_the_server() -> Result<(), Error> {
    let answered = served("pooled", true, async |docker, server, pooler| {
        let address = format!("host={pooler} port=6432 user=postgres dbname=postgres");
        match ran(docker, server, &["psql", &address, "--no-align", "--tuples-only", "--command", "select inet_server_port()"]).await? {
            (Some(0), said) => Ok(said),
            (code, said) => Err(io::Error::other(format!("psql through {pooler} ended {code:?}: {said}")).into()),
        }
    })
    .await?;
    assert_eq!(answered, "5432\n", "a client of `PgBouncer` at 6432, by the catalog's command and files, reaches the server at 5432 with the password");
    Ok(())
}
