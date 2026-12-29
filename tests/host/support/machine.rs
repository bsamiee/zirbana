use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::net::TcpListener;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{env, io};

use bollard::models::ExecConfig;
use fs_err::os::unix::fs::symlink;
use hyper::{Method, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use serde_json::{Value, json};
use sqlx::PgConnection;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_deployment::drift::{self, Field};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host};
use zirbana_deployment::ownership::{NAMESPACE, project};
use zirbana_deployment::record::Instance;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, DockerError, Label, Project};
use zirbana_docker_tests::Object;
use zirbana_faults::{Line, wire};
use zirbana_filesystem::{Cache, digest};
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::PORT;
use zirbana_state::Files;

use crate::database::server::login;
use crate::support::endpoint::{listening, local_docker};
use crate::support::services::{recorded_port, secret};
use crate::support::{BUSYBOX, ENGINE, Report, changes, home, own, running, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "FROM public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends ca-certificates iproute2 openssh-server systemd-sysv \\
    && ln -s /dev/null /etc/systemd/system/systemd-sysctl.service && echo 'L /run/docker.sock - - - - /srv/relay/docker.sock' > /etc/tmpfiles.d/docker.conf
STOPSIGNAL SIGRTMIN+3
CMD [\"/sbin/init\"]
";

pub(crate) const WITHIN: Duration = Duration::from_mins(2);

const ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Machine {
    pub(crate) docker: Docker,
    pub(crate) project: Project,
    pub(crate) private: String,
    pub(crate) container: String,
    pub(crate) author: TempDir,
    pub(crate) runner: TempDir,
    folder: TempDir,
    assets: PathBuf,
    pub(crate) backend: Name,
    connection: Value,
    pub(crate) key: String,
    relay: Mutex<Option<AbortOnDropHandle<io::Result<()>>>>,
}

impl Machine {
    pub(crate) async fn start(purpose: &str) -> Result<Self, Box<dyn Error>> {
        const SSH: u16 = 2222;
        let (docker, folder, backend) = (local_docker().await?, home()?, Name::try_new(unique(purpose))?);
        let (project, container) = (project(&backend, &literal!(Name, "production")), unique("release-machine"));
        own(&docker, &[Object::Named(&container), Object::Image(&container), Object::Image(&format!("{NAMESPACE}/{backend}/web")), Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
        let [user, sshd, relay] = ["home", "sshd", "relay"].map(|part| folder.path().join(part));
        [&user, &sshd, &relay].into_iter().try_for_each(fs_err::create_dir)?;
        let [host, login] = [PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?, PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?];
        host.write_openssh_file(sshd.join("host"), LineEnding::LF)?;
        fs_err::write(sshd.join("authorized"), login.public_key().to_openssh()?)?;
        let [third, second, first] = UnwrapErr(SysRng).random::<[u8; 3]>();
        let private = Ipv4Addr::new(10, first, second, third).to_string();
        let address = Ipv4Addr::new(127, first, second, third.max(2));
        let settings = format!("ListenAddress {address}:{SSH}\nHostKey /etc/ssh/sshd_config.d/host\nAuthorizedKeysFile /etc/ssh/sshd_config.d/authorized\nStrictModes no\nUsePAM no\n");
        fs_err::write(sshd.join("machine.conf"), settings)?;
        let mounts = [format!("--volume={}:/etc/ssh/sshd_config.d:ro", sshd.display()), format!("--volume={}:/srv/relay", relay.display())];
        let (assets, libraries) = match env::var_os(ASSETS) {
            Some(path) => (PathBuf::from(path), Vec::new()),
            None => (folder.path().to_owned(), bundle(folder.path()).await?),
        };
        let options = ["run", "--detach", "--privileged", "--cgroupns=private", "--tmpfs=/run", "--network=host", "--env=container=docker", "--name", &container];
        let arguments = options.into_iter().chain(mounts.iter().chain(&libraries).map(String::as_str)).chain([container.as_str()]);
        zirbana_docker_tests::docker(&["build", "--quiet", "--tag", &container, "-"], IMAGE)?;
        zirbana_docker_tests::docker(&arguments.collect::<Vec<_>>(), "")?;
        let assign = ["ip", "address", "add", &private, "dev", "lo", "valid_lft", "1800", "preferred_lft", "1800", "noprefixroute"].map(str::to_owned);
        let (ready, assigned) = tokio::join!(listening(address, SSH, WITHIN), docker.output(&container, ExecConfig { cmd: Some(assign.into()), ..ExecConfig::default() }));
        ready?;
        assigned?;
        let connection = json!({ "capacity": { "ssh": { "host": address, "port": SSH } }, "connection": { "host": { "hostKey": host.public_key().to_openssh()? } } });
        let [author, runner] = [TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?, TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?];
        let machine = Self { docker, project, private, container, author, runner, folder, assets, backend, connection, key: login.to_openssh(LineEnding::LF)?.to_string(), relay: Mutex::default() };
        machine.reconnect()?;
        Ok(machine)
    }

    // --- [DOCKER_CONNECTION]

    pub(crate) fn relayed(&self, relay: impl FnOnce(&Path, &Path) -> io::Result<AbortOnDropHandle<io::Result<()>>>) -> io::Result<()> {
        let engine = self.docker.host().local_socket().ok_or_else(|| io::Error::other("the machine needs a local Docker socket"))?;
        let mut held = self.relay.lock();
        let socket = self.path("relay/docker.sock");
        held.take().map(|_| fs_err::remove_file(&socket)).transpose()?;
        *held = Some(relay(&socket, engine)?);
        Ok(())
    }

    pub(crate) fn through(&self, line: &Arc<Line>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<()> {
        self.relayed(|socket, engine| wire::http(socket, engine, line, is_effect))
    }

    pub(crate) fn reconnect(&self) -> io::Result<()> { self.relayed(wire::relay) }

    pub(crate) fn disconnect(&self) -> io::Result<()> {
        let mut held = self.relay.lock();
        fs_err::remove_file(self.path("relay/docker.sock"))?;
        drop(held.take());
        Ok(())
    }

    // --- [DEFINITIONS]

    pub(crate) fn named(&self, id: &str) -> Value { with(self.connection.clone(), &json!({ "id": id })) }

    pub(crate) fn routed(&self, process: &str) -> Value {
        json!({
            "networks": self.network("machine:web"),
            "zone": { "cloudflare.zone": { "id": "zone:example.org" } }, "ingress": { "machine": "machine:web" },
            "routes": [{ "target": process, "visibility": "private" }], "place": [{ "workload": process, "on": "machine:web", "replicas": 2 }]
        })
    }

    pub(crate) fn network(&self, machine: &str) -> Value {
        let range = format!("{}/32", self.private);
        json!([{ "id": "network:office", "blocks": [range], "subnets": [{ "cidr": range, "machines": [machine] }] }])
    }

    pub(crate) fn define(&self, apps: &Value, environment: &Value) -> io::Result<()> { self.define_in(&Value::Null, apps, environment) }

    pub(crate) fn define_in(&self, network: &Value, apps: &Value, environment: &Value) -> io::Result<()> {
        let production = with(json!({ "id": "environment:production", "machines": [self.named("machine:web")] }), environment);
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "network": network, "apps": apps, "environments": [production] });
        let module = format!("export default {document};\n");
        [&self.author, &self.runner].into_iter().try_for_each(|checkout| fs_err::write(checkout.path().join("backend.ts"), &module))
    }

    // --- [COMMANDS]

    pub(crate) fn exec(&self, command: &[&str]) -> io::Result<String> { zirbana_docker_tests::docker(&[&["exec", self.container.as_str()], command].concat(), "") }

    pub(crate) fn use_authorized_keys(&self) -> io::Result<()> {
        self.exec(&["install", "-Dm600", "/etc/ssh/sshd_config.d/authorized", "/root/.ssh/authorized_keys"])?;
        fs_err::write(self.path("sshd/authorized.conf"), "AuthorizedKeysFile .ssh/authorized_keys\n")?;
        self.exec(&["systemctl", "restart", "ssh.service"]).map(drop)
    }

    pub(crate) fn engine(&self, arguments: &[&str]) -> Command { self.command(&self.author, arguments) }

    pub(crate) fn elsewhere(&self, arguments: &[&str]) -> Command { self.command(&self.runner, arguments) }

    fn command(&self, checkout: &TempDir, arguments: &[&str]) -> Command {
        let mut command = Command::new(ENGINE);
        command
            .env_clear()
            .envs(env::var_os("PATH").map(|path| ("PATH", path)))
            .env(ASSETS, &self.assets)
            .env("HOME", self.path("home"))
            .env("DOCKER_HOST", format!("unix://{}", self.path("absent.sock").display()))
            .envs(["ZIRBANA_MACHINE_WEB_KEY", "ZIRBANA_MACHINE_EDGE_KEY"].map(|variable| (variable, &self.key)))
            .current_dir(checkout)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    pub(crate) fn host(&self) -> Result<Host, Box<dyn Error>> {
        Ok(Host {
            root: self.author.path().to_owned(),
            secret_root: None,
            sql: None,
            home: self.path("home"),
            path: env::var_os("PATH").unwrap_or_default(),
            engine: Engine::read(ENGINE.into())?,
            started: Timestamp::now(),
        })
    }

    pub(crate) async fn apply(&self) -> Result<Report, Box<dyn Error>> {
        let mut command = self.engine(&["apply", "--json", "production"]);
        let applied = timeout(WITHIN, command.envs(internet()).output()).await.map_err(|error| format!("applying {} after {WITHIN:?}: {error}", self.project.name))??;
        Report::read(&applied)
    }

    pub(crate) async fn drift(&self) -> Result<drift::Report, Box<dyn Error>> {
        let response = succeeded(timeout(WITHIN, self.engine(&["drift", "--json", "production"]).envs(internet()).output()).await??)?;
        let report: drift::Report = zirbana::decoding::read(response.as_bytes())?;
        report.unread.is_empty().ok_or_else(|| format!("incomplete drift observations: {:?}", report.unread))?;
        Ok(report)
    }

    pub(crate) async fn plan(&self) -> Result<Value, Box<dyn Error>> {
        let output = timeout(WITHIN, self.engine(&["plan", "--json", "production"]).envs(internet()).output()).await??;
        let plan: Value = zirbana::decoding::read(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        let failures = plan.get("failures").and_then(Value::as_array).ok_or_else(|| format!("the plan omitted its failures: {output:?}"))?;
        match (ExitCode::try_from(output.status), failures.as_slice()) {
            (Ok(ExitCode::Ok), []) | (Ok(ExitCode::Unavailable), [_, ..]) => Ok(plan),
            _ => Err(format!("the exit disagrees with the plan: {output:?}").into()),
        }
    }

    pub(crate) async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    pub(crate) async fn saved(&self, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        succeeded(self.engine(arguments).arg("--out").arg(self.path("plan.json")).envs(internet()).output().await?)
    }

    pub(crate) async fn replayed(&self) -> Result<Output, Box<dyn Error>> {
        Ok(timeout(WITHIN, self.elsewhere(&["apply", "--json", "--plan"]).arg(self.path("plan.json")).envs(internet()).output()).await??)
    }

    // --- [OBSERVATIONS]

    pub(crate) fn store(&self) -> ClaimStore { ClaimStore::new(Files::new(EngineHome::User(&self.path("home")).path(Location::Directory(Directory::Store))), &self.backend, None) }

    pub(crate) async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store().read(&literal!(Name, "production")).await?) }

    pub(crate) async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> { running(&self.docker, &self.project).await }

    pub(crate) async fn volumes(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let (listed, complete) = self.docker.volume_inventory(HashMap::new()).await?;
        complete.ok_or("Docker returned an incomplete volume inventory")?;
        let prefix = self.project.container_name("");
        let owned = listed.into_iter().filter(|volume| volume.name.starts_with(&prefix) || self.project.owns(Some(&volume.labels)));
        Ok(owned.map(|volume| volume.name).collect())
    }

    pub(crate) async fn postgres(&self, database: &str) -> Result<PgConnection, Box<dyn Error>> {
        let state = self.state().await?;
        let server = state.services.instances.values().find(|held| held.ports.contains_key(&PORT)).ok_or("no PostgreSQL server is recorded")?;
        Ok(login(recorded_port(server, PORT)?, "postgres", secret(server, Generated::Password)?, database).await?)
    }

    pub(crate) async fn served(&self, host: &str) -> Result<String, DockerError> { self.visited(host, &format!("http://{}:8081", self.private)).await }

    pub(crate) async fn visited(&self, host: &str, entrance: &str) -> Result<String, DockerError> {
        let command = ["wget", "-qO-", "--header", &format!("Host: {host}"), &format!("{entrance}/")].map(str::to_owned);
        let answer = self.docker.output(&self.project.container_name("ingress.proxy"), ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
        Ok(String::from_utf8_lossy_owned(answer))
    }

    pub(crate) async fn changes<T>(&self, work: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> { changes(&self.docker, &self.project, work).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn field<'report>(report: &'report drift::Report, address: &Address, name: &str) -> Option<&'report Field> {
    report.differences.iter().filter(|item| &item.address == address).flat_map(|item| &item.fields).find(|item| item.name == name)
}

pub(crate) fn object_server(state: &Snapshot) -> Result<&Instance, Box<dyn Error>> {
    let servers = state.services.instances.values().filter(|server| server.secrets.contains_key(&Generated::AccessKeyId));
    servers.exactly_one().map_err(|found| format!("expected one object server, found {}", found.count()).into())
}

pub(crate) fn handover<'events>(events: &'events [String], former: &str, next: &str) -> Vec<&'events str> {
    events
        .iter()
        .filter_map(|event| {
            let mut parts = event.split_ascii_whitespace();
            let (action, id) = (parts.next()?, parts.next()?);
            ((action == "die" && id == former) || (action == "start" && id == next)).then_some(action)
        })
        .collect()
}

pub(crate) fn with(mut stated: Value, fields: &Value) -> Value {
    stated.as_object_mut().into_iter().for_each(|held| held.extend(fields.as_object().cloned().unwrap_or_default()));
    stated
}

pub(crate) fn app(name: &str, resources: &Value, processes: &Value) -> Value {
    json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "resources": resources, "processes": processes })
}

fn httpd(word: &str, port: u16) -> Value {
    json!({ "entry": ["sh", "-c", format!("mkdir /www && printf {word} > /www/index.html && exec httpd -f -p {port} -h /www")], "keep": { "ready": { "tcp": port }, "stop": { "within": "1s" } } })
}

pub(crate) fn unrouted(word: &str) -> Value { httpd(word, 8080) }

pub(crate) fn answering(word: &str) -> Value { with(unrouted(word), &json!({ "port": 8080 })) }

pub(crate) fn loopback_server() -> io::Result<impl Fn(&str) -> Value> {
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
    Ok(move |word: &str| with(httpd(word, port), &json!({ "port": port })))
}

async fn bundle(folder: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let asset = match env::consts::ARCH {
        "x86_64" => "zirbana-linux-x64",
        "aarch64" => "zirbana-linux-arm64",
        arch => return Err(format!("no Linux engine for {arch}").into()),
    };
    let file = fs_err::metadata(ENGINE)?;
    let key = format!("{}.{}.{}.{}", file.dev(), file.ino(), file.mtime(), file.mtime_nsec());
    let cache = Cache::new(Path::new(env!("CARGO_TARGET_TMPDIR")).join("engines"), ENGINE.into());
    let hash = cache.get_or_insert::<io::Error>(&key, ENGINE, async || tokio::task::spawn_blocking(|| digest(fs_err::File::open(ENGINE)?).map(Vec::from)).await?).await?;
    symlink(ENGINE, folder.join(asset))?;
    fs_err::write(folder.join("SHA256SUMS"), format!("{}  {asset}\n", hex::encode(hash)))?;
    let libraries = cfg_select! {
        all(target_env = "gnu", not(target_feature = "crt-static")) => succeeded(Command::new(ENGINE).env_clear().env("LD_TRACE_LOADED_OBJECTS", "1").output().await?)?,
        _ => String::new(),
    };
    let paths = libraries.split_ascii_whitespace().filter(|path| path.starts_with("/nix/store/")).unique();
    Ok(paths.map(|path| format!("--volume={path}:{path}:ro")).collect())
}

pub(crate) fn internet() -> impl Iterator<Item = (&'static str, OsString)> {
    ["https_proxy", "NO_PROXY", "SSL_CERT_FILE", "NETBIRD_TOKEN", "DIGITALOCEAN_TOKEN", "CLOUDFLARE_API_TOKEN"].into_iter().filter_map(|name| Some((name, env::var_os(name)?)))
}
