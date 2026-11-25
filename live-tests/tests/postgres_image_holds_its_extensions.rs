//! Trial [12] of `docs/ARCHITECTURE.md` section 09: the PostgreSQL member's image, built from `crates/catalog/src/postgres.Dockerfile` through
//! the driver's quiet `/build`, starts under the command and the variable the catalog's `machine` form gives (decisions 268 and 453), lists in
//! `pg_available_extension_versions` the names `crates/catalog/src/postgres.extensions` holds (decision 443), creates each of them in one
//! database, runs the worker of `pg_partman` on the `queue` database (decision 318), sends and reads through pgmq (decision 323), and runs `PgBouncer`
//! by the catalog's command and two files, which takes a client to the server (decisions 269 and 494).
//!
//! Each case reaches the daemon of the `docker` program's current context through the engine's transport, pulls the Dockerfile's base by
//! digest, builds the image as `zirbana-trial-image-postgres:extensions`, and starts the instance `zirbana-trial-image-<case>` on the network
//! of that name. It removes what a killed run left under those names before it starts, and its containers with their volumes, the network,
//! and the tag before it asserts. The cases run one at a time, since each builds the one image (`.config/nextest.toml`).

use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use bollard::errors::Error;
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, HostConfig, NetworkCreateRequest};
use bollard::query_parameters::{BuildImageOptions, CreateContainerOptions, CreateImageOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions, UploadToContainerOptions};
use bollard::{Docker, body_full};
use futures::TryStreamExt as _;
use secrecy::{ExposeSecret as _, SecretString};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_catalog::{Category, Machine, Member, Server, machine};
use zirbana_drivers::docker::{built, reached};
use zirbana_types::{Generated, Name, Ready};

const EXTENSIONS: &str = include_str!("../../crates/catalog/src/postgres.extensions");
/// A password holding `"`, which the pooler's auth file doubles.
const PASSWORD: &str = "zirbana\"trial";

/// Runs `command` in `container` with the instance's password as `PGPASSWORD`, the variable `psql` and `pg_isready` read, and returns its exit
/// code and what it wrote.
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

/// Runs `command` in `container` until it exits 0, every 200 ms within `within`, and returns what it wrote, or fails naming what it last wrote,
/// or the container's last lines where it ended.
async fn until(docker: &Docker, container: &str, command: &[impl AsRef<str>], within: Duration) -> Result<String, Error> {
    let deadline = Instant::now() + within;
    loop {
        match ran(docker, container, command).await {
            Ok((Some(0), said)) => return Ok(said),
            Ok((code, said)) if Instant::now() > deadline =>
                return Err(io::Error::other(format!("`{}` in {container} still ended {code:?} after {within:?}: {said}", command.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(" "))).into()),
            Ok((_, _)) => time::sleep(Duration::from_millis(200)).await,
            Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => {
                let said = docker
                    .logs(container, Some(LogsOptions { stdout: true, stderr: true, tail: "12".to_owned(), ..LogsOptions::default() }))
                    .map_ok(|line| line.to_string())
                    .try_collect::<String>()
                    .await?;
                return Err(io::Error::other(format!("{container} ended, its last lines: {said}")).into());
            }
            Err(error) => return Err(error),
        }
    }
}

/// `psql` as `postgres` on database `database` of `container`, each statement in its own `-c`, stopping at the first error, rows unaligned.
async fn psql(docker: &Docker, container: &str, database: &str, statements: &[&str]) -> Result<String, Error> {
    let command =
        iter::chain(["psql", "--username=postgres", "--dbname", database, "--no-align", "--tuples-only", "--set=ON_ERROR_STOP=1"], statements.iter().flat_map(|statement| ["--command", statement]));
    match ran(docker, container, &command.collect::<Vec<_>>()).await? {
        (Some(0), said) => Ok(said),
        (code, said) => Err(io::Error::other(format!("psql on {database} ended {code:?} for {statements:?}: {said}")).into()),
    }
}

/// Builds the member's image, starts the instance `zirbana-trial-image-<case>` with its `PgBouncer` where `fronted`, waits on each by the
/// catalog's `ready`, runs `case` over the server's container and the pooler's, and removes both, their volumes, the network, and the tag.
async fn served<T>(case: &str, fronted: bool, run: impl AsyncFnOnce(&Docker, &str, &str) -> Result<T, Error>) -> Result<T, Error> {
    const DOCKERFILE: &str = include_str!("../../crates/catalog/src/postgres.Dockerfile");
    const IMAGE: &str = "zirbana-trial-image-postgres:extensions";
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    let docker = reached(Path::new(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))?;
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
    // Each container runs the case's image on the instance's network, with the files the catalog puts into it before its first start.
    let started = async |name: &str, container: &Server| {
        let body = ContainerCreateBody {
            image: Some(IMAGE.to_owned()),
            cmd: Some(container.command.iter().cloned().collect()),
            env: Some(container.env.iter().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            user: container.user.map(str::to_owned),
            host_config: Some(HostConfig { network_mode: Some(server.clone()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        docker.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        if !container.uploads.is_empty() {
            let mut archive = tar::Builder::new(Vec::new());
            container.uploads.iter().try_for_each(|upload| {
                let mut header = tar::Header::new_gnu();
                header.set_size(u64::try_from(upload.bytes.expose_secret().len()).map_err(io::Error::other)?);
                header.set_mode(0o600);
                header.set_uid(upload.uid.into());
                header.set_gid(upload.gid.into());
                archive.append_data(&mut header, upload.path.trim_start_matches('/'), upload.bytes.expose_secret())
            })?;
            docker.upload_to_container(name, Some(UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() }), body_full(archive.into_inner()?.into())).await?;
        }
        docker.start_container(name, None).await
    };
    swept().await?;
    let base = DOCKERFILE.lines().filter_map(|line| line.strip_prefix("FROM ")).find(|from| from.contains('@')).ok_or_else(|| io::Error::other("the Dockerfile names no base by digest"))?;
    docker.create_image(Some(CreateImageOptions { from_image: Some(base.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    let outcome = async {
        built(&docker, BuildImageOptions { t: Some(IMAGE.to_owned()), ..BuildImageOptions::default() }, DOCKERFILE.to_owned()).await.map_err(io::Error::other)?;
        docker.create_network(NetworkCreateRequest { name: server.clone(), ..NetworkCreateRequest::default() }).await?;
        let secrets = BTreeMap::from([(Generated::Password, SecretString::from(PASSWORD))]);
        let Machine { server: database, pooler: pool } =
            machine(Category::RelationalDatabase, Member::Postgres, &instance, &secrets).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
        started(&server, &database).await?;
        // The server's probe runs in its own container, and the pooler's port is tried from the server's, which holds `pg_isready`.
        let ready = |ready: &Ready| match ready {
            Ready::Exec(probe) => Ok((probe.exec.iter().cloned().collect::<Vec<_>>(), probe.within.as_ref().unsigned_abs())),
            Ready::Tcp(probe) => Ok((vec!["pg_isready".to_owned(), format!("--host={pooler}"), format!("--port={}", probe.tcp)], probe.within.as_ref().unsigned_abs())),
            Ready::Notify | Ready::Http(_) => Err(io::Error::other("the catalog states a probe the image holds no program for")),
        };
        let (probe, within) = ready(&database.ready)?;
        until(&docker, &server, &probe, within).await?;
        if let Some(pool) = pool.filter(|_| fronted) {
            started(&pooler, &pool).await?;
            let (tried, limit) = ready(&pool.ready)?;
            until(&docker, &server, &tried, limit).await?;
        }
        run(&docker, &server, &pooler).await
    }
    .await;
    let removed = swept().await;
    let untagged = docker.remove_image(IMAGE, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await;
    let outcome = outcome?;
    removed?;
    untagged?;
    Ok(outcome)
}

#[tokio::test]
async fn the_image_offers_the_extensions_the_catalog_lists() -> Result<(), Error> {
    let offered = served("offered", false, async |docker, server, _| psql(docker, server, "postgres", &["select distinct name from pg_available_extension_versions"]).await).await?;
    let (offered, listed) = (offered.lines().collect::<BTreeSet<_>>(), EXTENSIONS.lines().collect::<BTreeSet<_>>());
    assert_eq!(
        (&offered - &listed, &listed - &offered),
        (BTreeSet::new(), BTreeSet::new()),
        "decision 443: the image offers each name `postgres.extensions` lists and no other, read as (offered and unlisted, listed and not offered)"
    );
    Ok(())
}

#[tokio::test]
async fn every_listed_extension_is_created_in_one_database() -> Result<(), Error> {
    let statements = EXTENSIONS.lines().map(|name| format!("create extension if not exists \"{name}\" cascade")).collect::<Vec<_>>();
    let created = served("created", false, async |docker, server, _| {
        psql(docker, server, "postgres", &["create database extensions"]).await?;
        psql(docker, server, "extensions", &statements.iter().map(String::as_str).collect::<Vec<_>>()).await?;
        psql(docker, server, "extensions", &["select extname from pg_extension"]).await
    })
    .await?;
    assert_eq!(created.lines().collect::<BTreeSet<_>>(), EXTENSIONS.lines().collect::<BTreeSet<_>>(), "decision 323: one database holds every extension `postgres.extensions` lists");
    Ok(())
}

#[tokio::test]
async fn pg_partman_s_worker_keeps_the_queue_database_s_partitions() -> Result<(), Error> {
    // A set of daily partitions made two days ahead and holding one row, so the worker's maintenance makes the newest one again once it is dropped.
    const NEWEST: &str = "select max(child.relname) from pg_inherits join pg_class child on child.oid = inhrelid where inhparent = 'public.events'::regclass and child.relname <> 'events_default'";
    let (dropped, kept) = served("partman", false, async |docker, server, _| {
        psql(docker, server, "postgres", &["create database queue"]).await?;
        psql(
            docker,
            server,
            "queue",
            &[
                "create schema partman",
                "create extension pg_partman schema partman",
                "create table public.events (at timestamptz not null) partition by range (at)",
                "select partman.create_parent('public.events', 'at', '1 day', p_premake => 2)",
                "insert into public.events values (now())",
            ],
        )
        .await?;
        let dropped = psql(docker, server, "queue", &[NEWEST]).await?;
        psql(docker, server, "queue", &[&format!("drop table public.{}", dropped.trim_end())]).await?;
        // A reload sets the worker's latch, so it runs its maintenance at once in place of 3600 seconds later (pg_partman 5.5.1 `src/pg_partman_bgw.c:85-96`).
        psql(docker, server, "queue", &["select pg_reload_conf()"]).await?;
        // A name of no relation fails its cast to `regclass`, so `psql` exits 1 until the partition is back.
        let named = format!("select 'public.{}'::regclass", dropped.trim_end());
        let kept =
            until(docker, server, &["psql", "--username=postgres", "--dbname=queue", "--no-align", "--tuples-only", "--set=ON_ERROR_STOP=1", "--command", &named], Duration::from_secs(30)).await?;
        Ok((dropped, kept))
    })
    .await?;
    assert_eq!(kept, dropped, "decisions 268 and 318: the worker of `pg_partman`, preloaded as `postgres` on `queue`, makes the dropped partition {dropped} again");
    Ok(())
}

#[tokio::test]
async fn pgmq_reads_the_message_it_was_sent() -> Result<(), Error> {
    let read = served("pgmq", false, async |docker, server, _| {
        psql(docker, server, "postgres", &["create extension pgmq", "select pgmq.create('zirbana_trial')", r#"select pgmq.send('zirbana_trial', '{"sent": "zirbana-trial"}')"#]).await?;
        psql(docker, server, "postgres", &["select msg_id, message ->> 'sent' from pgmq.read('zirbana_trial', 30, 1)"]).await
    })
    .await?;
    assert_eq!(read, "1|zirbana-trial\n", "decision 323: pgmq 1.13.2's files make a queue that reads its first message, id 1, as it was sent");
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
    assert_eq!(answered, "5432\n", "decisions 269 and 494: a client of `PgBouncer` at 6432, by the catalog's command and files, reaches the server at 5432 with the password");
    Ok(())
}
