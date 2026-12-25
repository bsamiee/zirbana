use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions};
use oci_spec::image::Digest;
use reqwest::Url;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::postgres::PgConnection;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_deployment::host::Engine;
use zirbana_deployment::ownership::{NAMESPACE, checkout};
use zirbana_docker::Label;
use zirbana_docker_tests::Object;

use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{home, own, removed, session, unique};

#[tokio::test]
async fn up_serves_a_built_app_exec_reuses_its_database_and_interrupt_releases_the_session() -> Result<(), Box<dyn Error>> {
    let backend = unique("host-up");
    let repository = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."));
    let home = home()?;
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let app = root.path().join("portfolio");
    let sdk = Url::from_file_path(repository.join("sdks/typescript/zirbana/definition.ts")).map_err(|()| "cannot form the SDK module URL")?;
    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
    let definition = format!(
        r#"import {{ app, backend, node, postgres }} from "{sdk}";
export default backend("{backend}", app("portfolio", node("./portfolio", {{ build: ["sh", "-c", "printf %s \\"$BUILD_LEVEL\\" > level"], env: {{ BUILD_LEVEL: "logLevel" }} }}), {{
    resources: {{ db: postgres() }},
    settings: {{ logLevel: "notice" }},
    processes: {{
        web: {{ entry: ["node", "server.js"], port: {port}, memory: "64MiB", cpus: 1, keep: {{ ready: {{ http: "/ready" }} }} }},
        work: {{ entry: ["node", "--input-type=module", "-e", "import {{ resources }} from './zirbana/resources.ts'; process.exitCode = resources().logLevel === 'notice' ? 0 : 23"], run: "release" }}
    }}
}}));
"#
    );
    fs_err::tokio::create_dir_all(&app).await?;
    fs_err::tokio::write(root.path().join("backend.ts"), definition).await?;
    fs_err::tokio::write(app.join("package.json"), r#"{"name":"portfolio","version":"1.0.0","type":"module","engines":{"node":"^24"},"packageManager":"pnpm@13.0.0-alpha.0"}"#).await?;
    fs_err::tokio::write(app.join("backend"), &backend).await?;
    fs_err::tokio::write(app.join("pnpm-lock.yaml"), include_str!("../fixtures/bases/lone/pnpm-lock.yaml")).await?;
    fs_err::tokio::write(
        app.join("server.js"),
        "import { createServer } from 'node:http';
import { createConnection } from 'node:net';
import { readFileSync } from 'node:fs';
import { resources } from './zirbana/resources.ts';
const { db, logLevel } = resources();
const direct = new URL(db.url);
const pooled = new URL(db.poolUrl);
const dial = ({ hostname, port }) => new Promise((resolve, reject) => {
    const socket = createConnection({ host: hostname, port: Number(port) });
    socket.once('connect', () => {
        socket.destroy();
        resolve(hostname);
    });
    socket.once('error', reject);
    socket.setTimeout(2_000, () => socket.destroy(new Error(`unreachable: ${hostname}:${port}`)));
});
createServer(async ({ url }, response) => {
    try {
        const [server, pooler] = await Promise.all([dial(direct), dial(pooled)]);
        return url === '/ready'
            ? response.writeHead(204).end()
            : response.writeHead(200, { 'content-type': 'application/json' })
                .end(JSON.stringify({ direct: server, pooled: pooler, log: logLevel, built: readFileSync('level', 'utf8'), path: url }));
    } catch (failure) {
        response.writeHead(503).end(failure.message);
    }
}).listen(Number(process.env.PORT), '0.0.0.0');
",
    )
    .await?;
    let git = async |arguments: &[&str]| Command::new("git").current_dir(root.path()).args(arguments).status().await?.exit_ok().map_err(io::Error::other);
    git(&["init", "--quiet"]).await?;
    git(&["add", "."]).await?;
    git(&["-c", "user.name=Host Fixture", "-c", "user.email=fixture@zirbana.invalid", "commit", "--quiet", "-m", "portfolio fixture"]).await?;

    let docker = local_docker().await?;
    let endpoint = docker_host()?;
    let project = checkout(&backend.parse()?, &fs_err::canonicalize(root.path())?).name;
    own(&docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project), Object::Image(&format!("zirbana/{backend}/portfolio"))])?;
    let filters = || Some([("label".to_owned(), vec![format!("zirbana.project={project}")])].into());
    let containers = async || {
        let listed = docker.api().list_containers(Some(ListContainersOptions { all: true, filters: filters(), ..ListContainersOptions::default() })).await?;
        listed
            .into_iter()
            .map(|held| {
                let name = held.names.as_ref().and_then(|names| names.first()).ok_or("Docker omitted a container name")?;
                let id = held.id.ok_or("Docker omitted a container ID")?;
                Ok::<_, Box<dyn Error>>((name.trim_start_matches('/').to_owned(), id))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()
    };
    let run = |arguments: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command.args(arguments).current_dir(root.path()).env("HOME", home.path()).env("DOCKER_HOST", &endpoint).stdin(Stdio::null()).kill_on_drop(true);
        command
    };

    let mut session = session(home.path()).await?;
    let diagnostics = home.path().join("up.stderr");
    let mut up = run(&["up"]).stdout(Stdio::piped()).stderr(fs_err::File::create(&diagnostics)?.into_parts().0).spawn()?;
    let outcome = async {
        let mut lines = BufReader::new(up.stdout.take().ok_or("up has no stdout")?).lines();
        let ready = format!("app:portfolio/process:web ready at 127.0.0.1:{port} (");
        let completed = "app:portfolio/process:work completed (";
        let mut reports = BTreeMap::new();
        timeout(Duration::from_mins(10), async {
            while reports.len() < 2 {
                let line = lines.next_line().await?.ok_or_else(|| io::Error::other(format!("up closed before readiness and completion: {reports:?}")))?;
                for (process, digest) in
                    [ready.as_str(), completed].into_iter().filter_map(|prefix| line.strip_prefix(prefix).and_then(|text| text.strip_suffix(')')).map(|digest| (prefix, digest.to_owned())))
                {
                    assert!(reports.insert(process, digest).is_none(), "duplicate process outcome: {line}");
                }
            }
            Ok::<_, io::Error>(())
        })
        .await??;
        let image = reports.get(ready.as_str()).ok_or("up reported no serving image")?.parse::<Digest>()?;
        let work_image = reports.get(completed).ok_or("up reported no completed image")?.parse::<Digest>()?;
        assert_eq!(image, work_image, "one build supplies both processes of the app");

        let server = "main-app-portfolio-db";
        let pooler = "main-app-portfolio-db-pgbouncer";
        let web = format!("zirbana.{project}.app.portfolio.web");
        let held = containers().await?;
        let expected = [format!("zirbana.{project}.{server}"), format!("zirbana.{project}.{pooler}"), web.clone()];
        assert_eq!(held.keys().cloned().collect::<BTreeSet<_>>(), BTreeSet::from(expected), "the one-shot workload has already been removed");
        let web = docker.api().inspect_container(held.get(&web).ok_or("the web process is missing")?, None).await?;
        assert_eq!(web.image.as_deref(), Some(image.as_ref()), "the reported image is the one Docker is serving");
        let limits = web.host_config.as_ref().ok_or("Docker omitted the app's resource limits")?;
        let target = format!("{port}/tcp");
        let published = port.to_string();
        let ports = web.network_settings.as_ref().and_then(|network| network.ports.as_ref()).and_then(|ports| ports.get(&target)).and_then(Option::as_ref).ok_or("Docker did not publish the port")?;
        let bindings = ports.iter().map(|mapping| (mapping.host_ip.as_deref(), mapping.host_port.as_deref())).collect::<Vec<_>>();
        assert_eq!(
            (limits.memory, limits.nano_cpus, bindings.as_slice()),
            (Some(64 * 1024 * 1024), Some(1_000_000_000), [(Some("127.0.0.1"), Some(published.as_str()))].as_slice()),
            "Docker holds the process's declared limits and published address"
        );

        let received = reqwest::Client::builder().timeout(Duration::from_secs(10)).build()?.get(format!("http://127.0.0.1:{port}/portfolio")).send().await?.error_for_status()?.json::<Value>().await?;
        assert_eq!(received, json!({"direct":server, "pooled":pooler, "log":"notice", "built":"notice", "path":"/portfolio"}));
        let output = timeout(
            Duration::from_mins(1),
            run(&[
                "exec",
                "app:portfolio",
                "--",
                "node",
                "--input-type=module",
                "-e",
                "
import { resources } from './portfolio/zirbana/resources.ts';
const { db, logLevel } = resources();
process.stdout.write(JSON.stringify([db.url, db.poolUrl, db.readUrl, logLevel]));
process.stderr.write('portfolio command reached');
process.exitCode = 23;
",
            ])
            .output(),
        )
        .await??;
        assert_eq!(output.status.code(), Some(23), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(output.stderr, b"portfolio command reached");
        let [direct, pool, reader, setting] = zirbana::decoding::read::<[String; 4]>(&output.stdout)?;
        assert_eq!(setting, "notice");
        let addresses = [&direct, &pool, &reader].map(|value| Url::parse(value));
        let [direct_address, pool_address, read_address] = addresses;
        let (direct_address, pool_address, read_address) = (direct_address?, pool_address?, read_address?);
        assert_eq!([&direct_address, &pool_address, &read_address].map(Url::host_str), [Some("127.0.0.1"); 3]);
        assert!(direct_address.port().is_some() && pool_address.port().is_some());
        assert_eq!(direct_address.port(), read_address.port());
        assert_ne!(direct_address.port(), pool_address.port());

        timeout(Duration::from_mins(1), async {
            let (writer, transaction, read) = tokio::join!(PgConnection::connect(&direct), PgConnection::connect(&pool), PgConnection::connect(&reader));
            let (mut writer, mut transaction, mut read) = (writer?, transaction?, read?);
            sqlx::raw_sql("CREATE TABLE portfolio_probe (value text NOT NULL); INSERT INTO portfolio_probe VALUES ('indigo')").execute(&mut writer).await?;
            let read_back = async |client: &mut PgConnection| sqlx::query_as::<_, (String, String)>("SELECT current_user::text, value FROM portfolio_probe").fetch_one(client).await;
            let (direct_row, pooled_row, reader_row) = tokio::join!(read_back(&mut writer), read_back(&mut transaction), read_back(&mut read));
            let actual = [direct_row?, pooled_row?, reader_row?];
            assert_eq!(
                actual.each_ref().map(|(role, value)| (role.as_str(), value.as_str())),
                [("portfolio_db", "indigo"), ("portfolio_db", "indigo"), ("portfolio_db_read", "indigo")],
                "all issued URLs reach the application's data with the appropriate role"
            );
            let refused = sqlx::query("UPDATE portfolio_probe SET value = 'wrong'").execute(&mut read).await;
            assert!(matches!(&refused, Err(sqlx::Error::Database(refusal)) if refusal.code().as_deref() == Some("25006")), "the generated read endpoint's write outcome: {refused:?}");
            Ok::<_, sqlx::Error>(())
        })
        .await??;
        assert_eq!(containers().await?, held, "exec uses the live service without launching app containers");
        Ok::<_, Box<dyn Error>>(held.into_values().collect::<Vec<_>>())
    }
    .await;

    let interrupted = async {
        match up.try_wait()? {
            Some(ended) => Ok(ended),
            None => {
                let pid = up.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("up has no process ID")?;
                match kill_process(pid, Signal::INT) {
                    Ok(()) | Err(Errno::SRCH) => {}
                    Err(source) => return Err(source.into()),
                }
                Ok::<_, Box<dyn Error>>(timeout(Duration::from_secs(30), up.wait()).await??)
            }
        }
    }
    .await;
    let reaped = match &interrupted {
        Ok(_) => Ok(()),
        Err(_) => timeout(Duration::from_secs(10), up.kill()).await.map_err(io::Error::from).flatten(),
    };
    drop(up);
    let released = async {
        let ids = outcome.as_ref().map_or_default(Vec::clone);
        removed(&docker, ids).await?;
        let ended = timeout(Duration::from_secs(30), session.wait()).await??;
        let (containers, networks, volumes) =
            tokio::join!(containers(), docker.api().list_networks(Some(ListNetworksOptions { filters: filters() })), docker.api().list_volumes(Some(ListVolumesOptions { filters: filters() })));
        Ok::<_, Box<dyn Error>>((ended, containers?, networks?, volumes?.volumes.unwrap_or_default()))
    }
    .await;
    drop(session);
    let diagnostic = || fs_err::read_to_string(&diagnostics).unwrap_or_else(|source| source.to_string());
    outcome.map_err(|source| format!("{source}\nup termination: {interrupted:?}\nreap: {reaped:?}\nstderr: {}", diagnostic()))?;
    assert!(interrupted?.success(), "up should exit successfully on SIGINT: {}", diagnostic());
    let (ended, left, networks, volumes) = released?;
    assert!(ended.success(), "the idle session should terminate successfully");
    assert!(left.is_empty() && networks.is_empty(), "the session left Docker resources: {left:?}, {networks:?}");
    assert_eq!(volumes.into_iter().map(|volume| volume.name).collect::<Vec<_>>(), [format!("zirbana.{project}.main-app-portfolio-db")]);
    let bound = timeout(Duration::from_secs(3), TcpStream::connect((Ipv4Addr::LOCALHOST, port))).await?;
    assert!(matches!(&bound, Err(source) if source.kind() == io::ErrorKind::ConnectionRefused), "web listener after session release: {bound:?}");
    let socket = home.path().join(format!(".zirbana/session/{}.sock", Engine::read(env!("CARGO_BIN_EXE_zirbana").into())?.version));
    assert!(!fs_err::tokio::try_exists(&socket).await?, "the session left its listener at {}", socket.display());
    Ok(())
}
