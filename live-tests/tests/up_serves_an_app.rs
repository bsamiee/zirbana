//! Slice S11 of `docs/research/phase-06-plan.md`, run as the built engine: `zirbana up` of a backend whose app requests a database, a bucket, a
//! cache, and kept data starts each part under the session label `<backend>.local`, makes each share, and prints each part's loopback ports and
//! the app's file; `zirbana exec` of that app beside it runs a command with the app's values set, through which a host process logs in to each
//! part as its share, and starts no second part; and once `up` ends on `INT`, the session process removes the parts and keeps their volumes
//! (`SHAPE.md` sections 04, 05.1, and 08, decisions 284, 287, 288, 331, 336, 361, 362, 473, 474, and 566).
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. The engine runs under a home of its own in
//! `/tmp`, whose engine endpoint links to that daemon's socket and, on a Mac, whose `limactl` is a stand-in that lists the engine's guest as
//! running at the release the engine pins, so no guest is made. The definition sits under the target folder, where Node finds the repository's
//! `zirbana` package. The backend is `zirbana-trial-front-06-s11`, and every container, network, and volume of its project is removed before the
//! case starts and on every path out, the session process awaited until it ends idle and its socket goes.

use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Stdio;

use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use http_body_util::BodyExt as _;
use hyper::{Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use redis::{ConnectionAddr, IntoConnectionInfo as _, RedisConnectionInfo, RedisError};
use rustix::process::{Pid, Signal, kill_process};
use rusty_s3::{Bucket, Credentials, S3Action as _, UrlStyle};
use sqlx::Connection as _;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_drivers::docker::reached;
use zirbana_planner::access::{RELEASE, endpoint};
use zirbana_types::Os;

use crate::support::{built, socket};

#[tokio::test]
async fn up_starts_each_part_an_exec_beside_it_reaches_and_its_end_removes_them() -> Result<(), Box<dyn Error>> {
    /// The backend of the case, whose project every object of the case is labelled with.
    const BACKEND: &str = "zirbana-trial-front-06-s11";
    /// The definition: one app on a node folder of its own, requesting a database, a bucket, a cache, and kept data, with one plain setting.
    const DEFINITION: &str = concat!(
        r#"export default { schema: "<version>", backend: "zirbana-trial-front-06-s11", apps: [{ id: "app:portfolio", source: { node: { folder: "./portfolio" } }, "#,
        r#"needs: { db: { postgres: { extensions: ["vector"] } }, files: { bucket: {} }, cache: "cache", sessions: "kv" }, settings: { logLevel: { setting: "info" } }, "#,
        r#"processes: { web: { replicas: 2 } } }] };"#,
    );
    /// Reads `read` each second until `holds` passes or `seconds` pass, returning the last reading.
    async fn awaited<T, E>(seconds: u64, read: impl AsyncFn() -> Result<T, E>, holds: impl Fn(&T) -> bool) -> Result<T, E> {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let mut last = read().await?;
        while !holds(&last) && Instant::now() <= deadline {
            time::sleep(Duration::from_secs(1)).await;
            last = read().await?;
        }
        Ok(last)
    }
    /// A removal Docker answers with 404, of an object already gone, as one done.
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let (engine, socket) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, socket().await?);
    let docker = reached(&socket)?;
    // A home of its own under `/tmp`, short enough for Lima's socket paths, whose engine endpoint links to the socket, and on a Mac whose
    // `limactl` lists the engine's guest as running at the pinned release.
    let home = tempfile::Builder::new().prefix("zirbana-trial-front-06-s11-").tempdir_in("/tmp")?;
    let folder = home.path().join(".zirbana");
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let endpoint = endpoint(system, &folder);
    if let Some(parent) = endpoint.parent().filter(|_| endpoint.starts_with(&folder)) {
        fs_err::tokio::create_dir_all(parent).await?;
        fs_err::tokio::symlink(&socket, &endpoint).await?;
        fs_err::tokio::create_dir_all(folder.join("bin")).await?;
        let listing = format!(r#"{{"status":"Running","cpus":4,"memory":4294967296,"param":{{"release":"{RELEASE}"}}}}"#);
        fs_err::tokio::write(folder.join("bin/limactl"), format!("#!/bin/sh\nprintf '%s\\n' '{listing}'\n")).await?;
        fs_err::tokio::set_permissions(folder.join("bin/limactl"), std::fs::Permissions::from_mode(0o755)).await?;
    }
    let root = tempfile::Builder::new().prefix("up-").tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    fs_err::tokio::write(root.path().join("backend.ts"), DEFINITION.replace("<version>", env!("CARGO_PKG_VERSION"))).await?;
    fs_err::tokio::create_dir_all(root.path().join("portfolio")).await?;
    let filters = || Some([("label".to_owned(), vec![format!("zirbana.project={BACKEND}.local")])].into());
    // Each container of the project, by its name, and each volume of it.
    let containers = async || {
        let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: filters(), ..ListContainersOptions::default() })).await?;
        Ok::<_, bollard::errors::Error>(listed.into_iter().filter_map(|held| Some((held.names.as_ref()?.first()?.trim_start_matches('/').to_owned(), held))).collect::<BTreeMap<_, _>>())
    };
    let volumes = async || {
        let listed = docker.list_volumes(Some(ListVolumesOptions { filters: filters() })).await?;
        Ok::<_, bollard::errors::Error>(listed.volumes.into_iter().flatten().map(|volume| volume.name).collect::<Vec<_>>())
    };
    // Removes every container, network, and volume of the project.
    let cleared = async || {
        for name in containers().await?.into_keys() {
            gone(docker.remove_container(&name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await)?;
        }
        gone(docker.remove_network(&format!("zirbana.{BACKEND}.local")).await)?;
        for name in volumes().await? {
            gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await)?;
        }
        Ok::<_, bollard::errors::Error>(())
    };
    let run = |arguments: &[&str]| {
        let mut command = Command::new(engine.as_std_path());
        command.args(arguments).current_dir(root.path()).env("HOME", home.path()).stdin(Stdio::null()).kill_on_drop(true);
        command
    };
    cleared().await?;
    let outcome = async {
        let mut up = run(&["up"]).stdout(Stdio::piped()).spawn()?;
        // `up` prints its parts and files once each part is ready and each share made, the member image built where Docker lacks it.
        let mut lines = BufReader::new(up.stdout.take().ok_or_else(|| io::Error::other("up has no stdout"))?).lines();
        let mut printed = Vec::new();
        while !printed.last().is_some_and(|last: &String| last.starts_with("file ")) {
            printed.push(time::timeout(Duration::from_mins(30), lines.next_line()).await??.ok_or_else(|| io::Error::other(format!("up ended after printing {printed:?}")))?);
        }
        let held = containers().await?;
        let labels = held.values().map(|summary| summary.labels.as_ref().and_then(|labels| labels.get("zirbana.session").cloned())).collect::<Vec<_>>();
        let exec = run(&["exec", "portfolio", "--", "env"]).output().await?;
        let values = String::from_utf8_lossy(&exec.stdout)
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(name, _)| name.starts_with("ZIRBANA_"))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect::<BTreeMap<_, _>>();
        let value = |name: &str| values.get(name).cloned().ok_or_else(|| io::Error::other(format!("exec set no `{name}`: {}", String::from_utf8_lossy(&exec.stderr))));
        let cached = async |key: &str| -> Result<String, RedisError> {
            let port = value(&format!("ZIRBANA_{key}_PORT"))?.parse::<u16>().map_err(io::Error::other)?;
            let info = ConnectionAddr::Tcp(value(&format!("ZIRBANA_{key}_HOST"))?, port).into_connection_info()?;
            let settings = RedisConnectionInfo::default().set_username(value(&format!("ZIRBANA_{key}_USER"))?).set_password(value(&format!("ZIRBANA_{key}_PASSWORD"))?);
            let mut connection = redis::Client::open(info.set_redis_settings(settings))?.get_multiplexed_async_connection().await?;
            let key = format!("{}seen", value(&format!("ZIRBANA_{key}_PREFIX"))?);
            redis::cmd("SET").arg(&key).arg("yes").query_async::<()>(&mut connection).await?;
            redis::cmd("GET").arg(&key).query_async::<String>(&mut connection).await
        };
        // A host process logs in to each part with its app's values alone, within a minute, since a refused login may wait on its server.
        let logins = time::timeout(Duration::from_mins(1), async {
            let mut database = PgConnection::connect(&value("ZIRBANA_DB_URL")?).await?;
            let database = sqlx::query_as::<_, (String, String, i32)>("select current_user::text, current_database()::text, rolconnlimit from pg_roles where rolname = current_user")
                .fetch_one(&mut database)
                .await?;
            let mut pooled = PgConnection::connect(&value("ZIRBANA_DB_POOL_URL")?).await?;
            let pooled = sqlx::query_as::<_, (String,)>("select current_user::text").fetch_one(&mut pooled).await?;
            let (cache, sessions) = (cached("CACHE").await?, cached("SESSIONS").await?);
            let bucket = Bucket::new(value("ZIRBANA_FILES_ENDPOINT")?.parse()?, UrlStyle::Path, value("ZIRBANA_FILES_BUCKET")?, value("ZIRBANA_FILES_REGION")?)?;
            let key = Credentials::new(value("ZIRBANA_FILES_ACCESS_KEY_ID")?, value("ZIRBANA_FILES_SECRET_ACCESS_KEY")?);
            let client = Client::builder(TokioExecutor::new()).build_http::<String>();
            let put = client.request(Request::put(bucket.put_object(Some(&key), "a.txt").sign(Duration::from_secs(60)).as_str()).body("kept".to_owned())?).await?.status();
            let got = client.request(Request::get(bucket.get_object(Some(&key), "a.txt").sign(Duration::from_secs(60)).as_str()).body(String::new())?).await?;
            let got = (got.status(), String::from_utf8_lossy(&got.into_body().collect().await?.to_bytes()).into_owned());
            Ok::<_, Box<dyn Error>>((database, pooled, cache, sessions, put, got))
        });
        let (database, pooled, cache, sessions, put, got) = logins.await??;
        let beside = containers().await?;
        // `INT` ends `up`, and the session process removes the parts 10 seconds after its hold closes.
        let pid = up.id().and_then(|pid| Pid::from_raw(pid.cast_signed())).ok_or_else(|| io::Error::other("up has no process id"))?;
        kill_process(pid, Signal::INT)?;
        let ended = up.wait().await?;
        let closed = Instant::now();
        let left = awaited(30, async || containers().await, BTreeMap::is_empty).await?;
        let removed = closed.elapsed();
        let kept = volumes().await?;
        let session = home.path().join(format!(".zirbana/session/{}.sock", env!("CARGO_PKG_VERSION")));
        awaited(120, async || fs_err::tokio::try_exists(&session).await, |present| !present).await?;
        Ok::<_, Box<dyn Error>>((printed, held, labels, (exec.status.code(), database, pooled, cache, sessions, put, got), beside, (ended.code(), left.len(), removed, kept)))
    }
    .await;
    let swept = cleared().await;
    let (printed, held, labels, reached, beside, (ended, left, removed, kept)) = outcome?;
    swept?;
    let started = held.keys().cloned().collect::<Vec<_>>();
    let project = format!("zirbana.{BACKEND}.local");
    let parts = ["postgres", "postgres-pgbouncer", "seaweedfs", "valkey-cache", "valkey-key-value"].map(|part| format!("{project}.{part}"));
    assert_eq!(started, parts, "decisions 109, 269, and 288: one part per category and member, PgBouncer beside PostgreSQL");
    assert!(labels.iter().all(|label| label.as_deref() == Some(&*format!("{BACKEND}.local"))), "decision 361: each part holds `<backend>.local`: {labels:?}");
    let named = ["postgres", "seaweedfs", "valkey-cache", "valkey-key-value"].map(|part| printed.iter().any(|line| line.starts_with(&format!("part {part}: 127.0.0.1:"))));
    assert_eq!((named, printed.last().map(String::as_str)), ([true; 4], Some("file ./portfolio/zirbana/resources.ts")), "decision 474: each part and the app's file: {printed:?}");
    let (status, database, pooled, cache, sessions, put, got) = reached;
    let role = "portfolio_db".to_owned();
    assert_eq!(
        (status, database, pooled, cache.as_str(), sessions.as_str(), put, got),
        (Some(0), (role.clone(), role.clone(), 2 * 4 + 2), (role,), "yes", "yes", StatusCode::OK, (StatusCode::OK, "kept".to_owned())),
        "decisions 287 and 331: the app's values reach each share from this computer, its database directly and through PgBouncer, and decision 566: its role's limit of its process's two replicas"
    );
    let ids = |listed: &BTreeMap<String, ContainerSummary>| listed.values().map(|summary| summary.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&beside), ids(&held), "decision 336: an `exec` beside `up` joins its parts and starts no second");
    assert_eq!((ended, left), (Some(0), 0), "decision 362: `up` ends on `INT`, and its parts end after its hold closes");
    assert!(removed >= Duration::from_secs(8), "decision 362: the parts end 10 seconds after the hold closes, not at once: {removed:?}");
    assert_eq!(kept.len(), 4, "decision 362: each part's volume is kept: {kept:?}");
    Ok(())
}
