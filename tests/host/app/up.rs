use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;

use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListVolumesOptions};
use futures::{TryStreamExt, stream};
use rustix::process::{Pid, Signal, kill_process};
use sqlx::Connection;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time;
use zirbana_docker::Label;
use zirbana_document::postgres::POOLER;

use crate::image::bases::ran;
use crate::support::endpoint::docker_host;
use crate::support::{Cleanup, local_docker, removed, session, unique};

#[tokio::test]
async fn up_builds_declared_processes_and_exec_reuses_their_parts() -> Result<(), Box<dyn Error>> {
    const DEFINITION: &str = concat!(
        r#"export default { schema: "<version>", backend: "<backend>", apps: [{ id: "app:portfolio", source: { node: { folder: "./portfolio" } }, "#,
        r#"needs: { db: { postgres: {} } }, settings: { logLevel: { setting: "info" } }, "#,
        r#"processes: { web: { entry: ["node", "server.js"], port: <port>, memory: "64MiB", cpus: 1, keep: { ready: {http: "/"} } },"#,
        r#"work: { entry: ["node", "-e", "console.log('once')"], once: true } } }] };"#,
    );
    let backend = unique("host-up");
    let engine = std::path::Path::new(env!("CARGO_BIN_EXE_zirbana"));
    let docker = local_docker().await?;
    let home = tempfile::TempDir::new_in("/tmp")?;
    let host = docker_host()?;
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let runner = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packages/javascript/zirbana/definition.ts");
    fs_err::tokio::write(root.path().join("package.json"), r#"{"type":"module"}"#).await?;
    let local = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = local.local_addr()?.port();
    drop(local);
    let definition = DEFINITION.replace("<version>", env!("CARGO_PKG_VERSION")).replace("<backend>", &backend).replace("<port>", &port.to_string());
    fs_err::tokio::write(root.path().join("backend.ts"), definition).await?;
    let app = root.path().join("portfolio");
    fs_err::tokio::create_dir_all(&app).await?;
    let manifest = r#"{"name":"portfolio","version":"1.0.0","engines":{"node":"^24"},"packageManager":"pnpm@13.0.0-alpha.0"}"#;
    fs_err::tokio::write(app.join("package.json"), manifest).await?;
    fs_err::tokio::write(app.join("pnpm-lock.yaml"), include_str!("../fixtures/bases/lone/pnpm-lock.yaml")).await?;
    let server = "const http = require('node:http');
const database = new URL(process.env.ZIRBANA_DB_URL);
const pool = new URL(process.env.ZIRBANA_DB_POOL_URL);
const body = JSON.stringify({ database: database.hostname, pool: pool.hostname, log: process.env.ZIRBANA_LOG_LEVEL });
http.createServer((_, response) => response.end(body)).listen(Number(process.env.PORT), '0.0.0.0');
";
    fs_err::tokio::write(app.join("server.js"), server).await?;
    let git = |arguments: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(&root).args(arguments);
        command
    };
    ran(&mut git(&["init", "--quiet"])).await?;
    ran(&mut git(&["add", "."])).await?;
    ran(&mut git(&["-c", "user.name=Host Fixture", "-c", "user.email=fixture@zirbana.invalid", "commit", "--quiet", "-m", "portfolio fixture"])).await?;
    let filters = || Some([("label".to_owned(), vec![format!("{}={backend}.local", Label::Project)])].into());
    let containers = async || {
        let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: filters(), ..ListContainersOptions::default() })).await?;
        Ok::<_, bollard::errors::Error>(listed.into_iter().filter_map(|held| Some((held.names.as_ref()?.first()?.trim_start_matches('/').to_owned(), held))).collect::<BTreeMap<_, _>>())
    };
    let volumes = async || {
        let listed = docker.list_volumes(Some(ListVolumesOptions { filters: filters() })).await?;
        Ok::<_, bollard::errors::Error>(listed.volumes.into_iter().flatten().map(|volume| volume.name).collect::<Vec<_>>())
    };
    let cleanup = Cleanup::labelled(&docker, Label::Project, format!("{backend}.local"), Some(format!("zirbana/{backend}/portfolio:")));
    let mut session = session(home.path()).await?;
    let run = |arguments: &[&str]| {
        let mut command = Command::new(engine);
        command.args(arguments).current_dir(&root).env("HOME", home.path()).env("DOCKER_HOST", &host).env("ZIRBANA_RUNNER", &runner).stdin(Stdio::null()).kill_on_drop(true);
        command
    };
    let project = format!("zirbana.{backend}.local");
    let main = "main-app-portfolio-db";
    let outcome = async {
        let mut up = run(&["up"]).stdout(Stdio::piped()).spawn()?;
        let mut lines = BufReader::new(up.stdout.take().ok_or_else(|| io::Error::other("up has no stdout"))?).lines();
        let complete = |text: &String| text.starts_with("process `web`");
        let printing = stream::try_unfold(Some(&mut lines), async |unfinished| match unfinished {
            None => Ok::<_, io::Error>(None),
            Some(reader) => Ok(reader.next_line().await?.map(|line| {
                let remaining = (!complete(&line)).then_some(reader);
                (line, remaining)
            })),
        });
        let printed = time::timeout(Duration::from_mins(10), printing.try_collect::<Vec<_>>()).await??;
        assert!(printed.last().is_some_and(complete), "up stopped before readiness: {printed:?}");
        let held = containers().await?;
        let web = docker.inspect_container(&format!("{project}.app.portfolio.web"), None).await?;
        let limits = web.host_config.as_ref().ok_or_else(|| io::Error::other("the web process has no Docker configuration"))?;
        let service = format!("{port}/tcp");
        let binding = web.network_settings.as_ref().and_then(|network| network.ports.as_ref()).and_then(|ports| ports.get(&service)).and_then(Option::as_ref).and_then(|ports| ports.first());
        let observed = (limits.memory, limits.nano_cpus, binding.and_then(|mapping| mapping.host_ip.as_deref()), binding.and_then(|mapping| mapping.host_port.as_deref()));
        assert_eq!(observed, (Some(67_108_864), Some(1_000_000_000), Some("127.0.0.1"), Some(port.to_string().as_str())), "the app preserves its resource limits and loopback port");
        let values = reqwest::get(format!("http://127.0.0.1:{port}/")).await?.error_for_status()?.json::<serde_json::Value>().await?;
        assert_eq!(values, serde_json::json!({"database":main,"pool":format!("{main}-{POOLER}"),"log":"info"}), "the app reads its bridge addresses and settings");
        let output =
            run(&["exec", "portfolio", "--", "node", "--print", "JSON.stringify([process.env.ZIRBANA_DB_URL,process.env.ZIRBANA_DB_POOL_URL,process.env.ZIRBANA_DB_READ_URL])"]).output().await?;
        assert!(output.status.success(), "exec exited with {}", output.status);
        let [direct_url, pool_url, read_url] = zirbana_document::read::<[String; 3]>(&output.stdout)?;
        let login = async |url: &str| {
            let mut connection = PgConnection::connect(url).await?;
            Ok::<_, Box<dyn Error>>(sqlx::query_scalar::<_, String>("SELECT current_user::text").fetch_one(&mut connection).await?)
        };
        let (writer, pool, reader) = time::timeout(Duration::from_mins(1), async { tokio::join!(login(&direct_url), login(&pool_url), login(&read_url)) }).await?;
        assert_eq!([writer?, pool?, reader?], ["portfolio_db", "portfolio_db", "portfolio_db_read"], "host exec reaches the writer and read-only roles and the pool");
        let beside = containers().await?;
        let ids = |listed: &BTreeMap<String, ContainerSummary>| listed.values().filter_map(|summary| summary.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&beside), ids(&held), "exec reuses existing parts without launching app processes");
        let pid = up.id().and_then(|pid| Pid::from_raw(pid.cast_signed())).ok_or_else(|| io::Error::other("up has no process id"))?;
        kill_process(pid, Signal::INT)?;
        let ended = up.wait().await?;
        removed(&docker, ids(&held)).await?;
        let kept = volumes().await?;
        assert!(ended.success(), "the held up command ends on SIGINT");
        assert_eq!(kept, [format!("{project}.{main}")], "the session leaves PostgreSQL's named data volume");
        let expected = [main.to_owned(), format!("{main}-{POOLER}"), "app.portfolio.web".to_owned()].map(|part| format!("{project}.{part}")).into_iter().collect::<BTreeSet<_>>();
        assert_eq!(held.into_keys().collect::<BTreeSet<_>>(), expected, "only the continuous process, PostgreSQL and its pooler remain");
        assert!(printed.iter().any(|line| line.starts_with("process `work` of `app:portfolio` completed (sha256:")), "the once process reports its completed release");
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let stopped = session.kill().await;
    let cleaned = cleanup.closed().await;
    outcome?;
    cleaned?;
    stopped?;
    Ok(())
}
