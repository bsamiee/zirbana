use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Stdio;

use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use redis::{ConnectionAddr, IntoConnectionInfo as _, RedisConnectionInfo, RedisError};
use rustix::process::{Pid, Signal, kill_process};
use sqlx::Connection as _;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_docker::{RELEASE, endpoint, reached};
use zirbana_document::postgres::POOLER;
use zirbana_document::{Category, Os, instance};
use zirbana_plan::{EngineHome, Own, Subfolder, kept};

use crate::support::built;
use crate::support::endpoint::guested;

#[tokio::test]
async fn up_starts_each_part_an_exec_beside_it_reaches_and_its_end_removes_them() -> Result<(), Box<dyn Error>> {
    const BACKEND: &str = "zirbana-trial-front-06-s11";
    const DEFINITION: &str = concat!(
        r#"export default { schema: "<version>", backend: "zirbana-trial-front-06-s11", apps: [{ id: "app:portfolio", source: { node: { folder: "./portfolio" } }, "#,
        r#"needs: { db: { postgres: { extensions: ["vector"] } }, files: { bucket: {} }, cache: "cache", sessions: "kv" }, settings: { logLevel: { setting: "info" } }, "#,
        r#"processes: { web: {}, work: {} } }] };"#,
    );
    async fn awaited<T, E>(seconds: u64, read: impl AsyncFn() -> Result<T, E>, holds: impl Fn(&T) -> bool) -> Result<T, E> {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let tries = stream::repeat(()).filter_map(async |()| match read().await {
            Ok(value) if !holds(&value) && Instant::now() <= deadline => {
                time::sleep(Duration::from_secs(1)).await;
                None
            }
            answer => Some(answer),
        });
        core::pin::pin!(tries).select_next_some().await
    }
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let (engine, socket) = (built("zirbana", &["--package", "zirbana-cli"], []).await?, guested().await?);
    let docker = reached(&socket)?;
    let home = tempfile::Builder::new().prefix("zirbana-trial-front-06-s11-").tempdir_in("/tmp")?;
    let folder = kept(EngineHome::User(home.path()), Own::Folder);
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let endpoint = endpoint(system, EngineHome::User(home.path()));
    futures::future::OptionFuture::from(endpoint.parent().filter(|_| endpoint.starts_with(&folder)).map(async |parent| {
        fs_err::tokio::create_dir_all(parent).await?;
        fs_err::tokio::symlink(&socket, &endpoint).await?;
        fs_err::tokio::create_dir_all(kept(EngineHome::User(home.path()), Own::In(Subfolder::Bin))).await?;
        let (listing, limactl) = (format!(r#"{{"status":"Running","cpus":4,"memory":4294967296,"param":{{"release":"{RELEASE}"}}}}"#), kept(EngineHome::User(home.path()), Own::Limactl));
        fs_err::tokio::write(&limactl, format!("#!/bin/sh\nprintf '%s\\n' '{listing}'\n")).await?;
        fs_err::tokio::set_permissions(&limactl, std::fs::Permissions::from_mode(0o755)).await?;
        io::Result::Ok(())
    }))
    .await
    .transpose()?;
    let root = tempfile::Builder::new().prefix("up-").tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    fs_err::tokio::write(root.path().join("backend.ts"), DEFINITION.replace("<version>", env!("CARGO_PKG_VERSION"))).await?;
    fs_err::tokio::create_dir_all(root.path().join("portfolio")).await?;
    let filters = || Some([("label".to_owned(), vec![format!("zirbana.project={BACKEND}.local")])].into());
    let containers = async || {
        let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: filters(), ..ListContainersOptions::default() })).await?;
        Ok::<_, bollard::errors::Error>(listed.into_iter().filter_map(|held| Some((held.names.as_ref()?.first()?.trim_start_matches('/').to_owned(), held))).collect::<BTreeMap<_, _>>())
    };
    let volumes = async || {
        let listed = docker.list_volumes(Some(ListVolumesOptions { filters: filters() })).await?;
        Ok::<_, bollard::errors::Error>(listed.volumes.into_iter().flatten().map(|volume| volume.name).collect::<Vec<_>>())
    };
    let cleared = async || {
        stream::iter(containers().await?.into_keys())
            .then(async |name| {
                gone(docker.remove_container(&name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await)?;
                Ok::<(), bollard::errors::Error>(())
            })
            .try_collect::<()>()
            .await?;
        gone(docker.remove_network(&format!("zirbana.{BACKEND}.local")).await)?;
        stream::iter(volumes().await?).then(async |name| gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await)).try_collect::<()>().await?;
        Ok::<_, bollard::errors::Error>(())
    };
    let run = |arguments: &[&str]| {
        let mut command = Command::new(engine.as_std_path());
        command.args(arguments).current_dir(&root).env("HOME", home.path()).stdin(Stdio::null()).kill_on_drop(true);
        command
    };
    cleared().await?;
    let outcome = async {
        let mut up = run(&["up"]).stdout(Stdio::piped()).spawn()?;
        let mut lines = BufReader::new(up.stdout.take().ok_or_else(|| io::Error::other("up has no stdout"))?).lines();
        let complete = |text: &String| text.starts_with("file ");
        let output = stream::unfold(Some(&mut lines), async |state| {
            let reader = state?;
            let line = time::timeout(Duration::from_mins(30), reader.next_line()).await.map(Result::transpose).transpose()?;
            let next = match &line {
                Ok(Ok(text)) if !complete(text) => Some(reader),
                _ => None,
            };
            Some((line, next))
        });
        let printed = output.try_collect::<Vec<_>>().await?.into_iter().collect::<io::Result<Vec<_>>>()?;
        printed.last().is_some_and(complete).then_some(()).ok_or_else(|| io::Error::other(format!("up ended after printing {printed:?}")))?;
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
        let logins = time::timeout(Duration::from_mins(1), async {
            let mut database = PgConnection::connect(&value("ZIRBANA_DB_URL")?).await?;
            let database = sqlx::query_as::<_, (String, String, i32, i32)>(
                "select current_user::text, current_database()::text, rolconnlimit,
                        current_setting('max_connections')::int
                      - current_setting('superuser_reserved_connections')::int
                      - current_setting('reserved_connections')::int
                   from pg_roles where rolname = current_user",
            )
            .fetch_one(&mut database)
            .await?;
            let mut pooled = PgConnection::connect(&value("ZIRBANA_DB_POOL_URL")?).await?;
            let pooled = sqlx::query_as::<_, (String,)>("select current_user::text").fetch_one(&mut pooled).await?;
            let (cache, sessions) = (cached("CACHE").await?, cached("SESSIONS").await?);
            let config = aws_sdk_s3::Config::builder()
                .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
                .endpoint_url(value("ZIRBANA_FILES_ENDPOINT")?)
                .region(Region::new(value("ZIRBANA_FILES_REGION")?))
                .credentials_provider(Credentials::new(value("ZIRBANA_FILES_ACCESS_KEY_ID")?, value("ZIRBANA_FILES_SECRET_ACCESS_KEY")?, None, None, env!("CARGO_PKG_NAME")))
                .force_path_style(true)
                .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
                .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
                .retry_config(RetryConfig::disabled())
                .build();
            let (client, bucket) = (aws_sdk_s3::Client::from_conf(config), value("ZIRBANA_FILES_BUCKET")?);
            client.put_object().bucket(&bucket).key("a.txt").body(ByteStream::from_static(b"kept")).send().await?;
            let got = client.get_object().bucket(&bucket).key("a.txt").send().await?.body.collect().await?.into_bytes();
            Ok::<_, Box<dyn Error>>((database, pooled, cache, sessions, String::from_utf8_lossy(&got).into_owned()))
        });
        let (database, pooled, cache, sessions, got) = logins.await??;
        let beside = containers().await?;
        let pid = up.id().and_then(|pid| Pid::from_raw(pid.cast_signed())).ok_or_else(|| io::Error::other("up has no process id"))?;
        kill_process(pid, Signal::INT)?;
        let ended = up.wait().await?;
        let closed = Instant::now();
        let left = awaited(30, async || containers().await, BTreeMap::is_empty).await?;
        let removed = closed.elapsed();
        let kept = volumes().await?;
        let session = home.path().join(format!(".zirbana/session/{}.sock", env!("CARGO_PKG_VERSION")));
        awaited(120, async || fs_err::tokio::try_exists(&session).await, |present| !present).await?;
        Ok::<_, Box<dyn Error>>((printed, held, labels, (exec.status.code(), database, pooled, cache, sessions, got), beside, (ended.code(), left.len(), removed, kept)))
    }
    .await;
    let swept = cleared().await;
    let (printed, held, labels, reached, beside, (ended, left, removed, kept)) = outcome?;
    swept?;
    let started = held.keys().cloned().collect::<Vec<_>>();
    let project = format!("zirbana.{BACKEND}.local");
    let [main, bucket, valkey, keys, proxy] =
        [Category::RelationalDatabase, Category::ObjectStorage, Category::Cache, Category::KeyValue, Category::ReverseProxy].map(|category| instance(category).to_string());
    let parts = BTreeSet::from([main.clone(), format!("{main}-{POOLER}"), bucket.clone(), valkey.clone(), keys.clone(), proxy]).into_iter().map(|part| format!("{project}.{part}")).collect::<Vec<_>>();
    assert_eq!(started, parts, "one part per instance, PgBouncer beside PostgreSQL, Traefik before the web process");
    assert!(labels.iter().all(|label| label.as_deref() == Some(&*format!("{BACKEND}.local"))), "each part holds `<backend>.local`: {labels:?}");
    let named = [main, bucket, valkey, keys].map(|part| printed.iter().any(|line| line.starts_with(&format!("part {part}: 127.0.0.1:"))));
    assert_eq!((named, printed.last().map(String::as_str)), ([true; 4], Some("file ./portfolio/zirbana/resources.ts")), "each part and the app's file: {printed:?}");
    let (status, (user, database, limit, capacity), pooled, cache, sessions, got) = reached;
    let role = "portfolio_db".to_owned();
    assert_eq!(
        (status, (user, database, (3..capacity).contains(&limit)), pooled, cache.as_str(), sessions.as_str(), got.as_str()),
        (Some(0), (role.clone(), role.clone(), true), (role,), "yes", "yes", "kept"),
        "direct and pooled logins share the app role, with room for both processes and exec (limit {limit}, capacity {capacity})"
    );
    let ids = |listed: &BTreeMap<String, ContainerSummary>| listed.values().map(|summary| summary.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&beside), ids(&held), "an `exec` beside `up` joins its parts and starts no second");
    assert_eq!((ended, left), (Some(0), 0), "`up` ends on `INT`, and its parts end after its hold closes");
    assert!(removed >= Duration::from_secs(8), "the parts end 10 seconds after the hold closes, not at once: {removed:?}");
    assert_eq!(kept.len(), 4, "each part's volume is kept: {kept:?}");
    Ok(())
}
