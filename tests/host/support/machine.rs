use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{env, io};

use bollard::models::ExecConfig;
use fs_err::os::unix::fs::symlink;
use hyper::{Method, Uri};
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tempfile::TempDir;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use zirbana::literal;
use zirbana::names::Name;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, project};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, DockerError, Host, Label, Project};
use zirbana_docker_tests::Object;
use zirbana_faults::{Line, wire};
use zirbana_filesystem::{Cache, digest};
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::PORT;
use zirbana_state::Files;

use crate::database::server::login;
use crate::support::endpoint::local_docker;
use crate::support::services::{recorded_port, secret};
use crate::support::{BUSYBOX, ENGINE, Report, changes, home, own, running, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "FROM public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends iproute2 openssh-server systemd-sysv \\
    && ln -s /dev/null /etc/systemd/system/systemd-sysctl.service && echo 'L /run/docker.sock - - - - /srv/relay/docker.sock' > /etc/tmpfiles.d/docker.conf
STOPSIGNAL SIGRTMIN+3
CMD [\"/sbin/init\"]
";

pub(crate) const WITHIN: Duration = Duration::from_mins(2);

const ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";

// --- [TYPES] ---------------------------------------------------------------------------

type Relay = AbortOnDropHandle<io::Result<()>>;

pub(crate) struct Machine {
    pub(crate) docker: Docker,
    pub(crate) project: Project,
    pub(crate) private: String,
    pub(crate) container: String,
    pub(crate) author: TempDir,
    pub(crate) runner: TempDir,
    folder: TempDir,
    assets: PathBuf,
    backend: Name,
    connection: Value,
    pub(crate) key: String,
    relay: Mutex<Option<Relay>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        let private = format!("10.{first}.{second}.{third}");
        let address = format!("127.{first}.{second}.{}", third.max(2));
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
        timeout(WITHIN, async {
            while TcpStream::connect((address.as_str(), SSH)).await.is_err() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        zirbana_docker_tests::docker(&["exec", &container, "ip", "address", "add", &private, "dev", "lo", "valid_lft", "1800", "preferred_lft", "1800", "noprefixroute"], "")?;
        let connection = json!({ "capacity": { "ssh": { "host": address, "port": SSH } }, "connection": { "host": { "hostKey": host.public_key().to_openssh()? } } });
        let [author, runner] = [TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?, TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?];
        let machine = Self { docker, project, private, container, author, runner, folder, assets, backend, connection, key: login.to_openssh(LineEnding::LF)?.to_string(), relay: Mutex::default() };
        machine.reconnect()?;
        Ok(machine)
    }

    pub(crate) fn relayed(&self, relay: impl FnOnce(&Path, &Path) -> io::Result<Relay>) -> io::Result<()> {
        let Host::Socket(engine) = self.docker.host() else { return Err(io::Error::other("the machine needs a local Docker socket")) };
        let mut held = self.relay.lock();
        let socket = self.path("relay/docker.sock");
        if held.take().is_some() {
            fs_err::remove_file(&socket)?;
        }
        *held = Some(relay(&socket, engine)?);
        Ok(())
    }

    pub(crate) fn through(&self, line: &Arc<Line>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<()> {
        self.relayed(|socket, engine| wire::http(socket, engine, line, is_effect))
    }

    pub(crate) fn reconnect(&self) -> io::Result<()> {
        self.relayed(|socket, engine| {
            let (listener, engine) = (UnixListener::bind(socket)?, engine.to_owned());
            Ok(AbortOnDropHandle::new(tokio::spawn(async move {
                let mut serving = JoinSet::new();
                loop {
                    let ((mut caller, _), engine) = (listener.accept().await?, engine.clone());
                    serving.spawn(async move { copy_bidirectional(&mut caller, &mut UnixStream::connect(engine).await?).await });
                }
            })))
        })
    }

    pub(crate) fn named(&self, id: &str) -> Value { with(self.connection.clone(), &json!({ "id": id })) }

    pub(crate) fn define(&self, apps: &Value, environment: &Value) -> io::Result<()> { self.define_in(&Value::Null, apps, environment) }

    pub(crate) fn define_in(&self, network: &Value, apps: &Value, environment: &Value) -> io::Result<()> {
        let production = with(json!({ "id": "environment:production", "machines": [self.named("machine:web")] }), environment);
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "network": network, "apps": apps, "environments": [production] });
        [&self.author, &self.runner].into_iter().try_for_each(|checkout| fs_err::write(checkout.path().join("backend.ts"), format!("export default {document};\n")))
    }

    pub(crate) fn disconnect(&self) -> io::Result<()> {
        drop(self.relay.lock().take());
        fs_err::remove_file(self.path("relay/docker.sock"))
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

    pub(crate) async fn apply(&self) -> Result<Report, Box<dyn Error>> { Report::read(&timeout(WITHIN, self.engine(&["apply", "--json", "production"]).envs(internet()).output()).await??) }

    pub(crate) async fn plan(&self) -> Result<Value, Box<dyn Error>> {
        let Output { stdout, stderr, .. } = timeout(WITHIN, self.engine(&["plan", "--json", "production"]).envs(internet()).output()).await??;
        Ok(zirbana::decoding::read(&stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&stderr)))?)
    }

    pub(crate) async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    pub(crate) async fn saved(&self, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        succeeded(self.engine(arguments).arg("--out").arg(self.path("plan.json")).envs(internet()).output().await?)
    }

    pub(crate) async fn replayed(&self) -> Result<Output, Box<dyn Error>> {
        Ok(timeout(WITHIN, self.elsewhere(&["apply", "--json", "--plan"]).arg(self.path("plan.json")).envs(internet()).output()).await??)
    }

    pub(crate) fn store(&self) -> ClaimStore { ClaimStore::new(Files::new(EngineHome::User(&self.path("home")).path(Location::Directory(Directory::Store))), &self.backend, None) }

    pub(crate) async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store().read(&literal!(Name, "production")).await?) }

    pub(crate) async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> { running(&self.docker, &self.project).await }

    pub(crate) async fn volumes(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let observed = self.docker.observe_project(&self.project, NonZero::<usize>::MIN).await.map_err(|failed| format!("{failed:?}"))?;
        Ok(observed.volumes.into_iter().map(|volume| volume.name).collect())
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

    pub(crate) fn exec(&self, command: &[&str]) -> io::Result<String> { zirbana_docker_tests::docker(&[&["exec", self.container.as_str()], command].concat(), "") }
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

pub(crate) fn unrouted(word: &str) -> Value {
    json!({ "entry": ["sh", "-c", format!("mkdir /www && printf {word} > /www/index.html && exec httpd -f -p 8080 -h /www")], "keep": { "ready": { "tcp": 8080 }, "stop": { "within": "1s" } } })
}

pub(crate) fn answering(word: &str) -> Value { with(unrouted(word), &json!({ "port": 8080 })) }

async fn bundle(folder: &Path) -> io::Result<Vec<String>> {
    let asset = match env::consts::ARCH {
        "x86_64" => "zirbana-linux-x64",
        "aarch64" => "zirbana-linux-arm64",
        arch => return Err(io::Error::other(format!("no Linux engine for {arch}"))),
    };
    let file = fs_err::metadata(ENGINE)?;
    let key = format!("{}.{}.{}.{}", file.dev(), file.ino(), file.mtime(), file.mtime_nsec());
    let cache = Cache::new(Path::new(env!("CARGO_TARGET_TMPDIR")).join("engines"), ENGINE.into());
    let hash = cache.get_or_insert::<io::Error>(&key, ENGINE, async || tokio::task::spawn_blocking(|| digest(fs_err::File::open(ENGINE)?).map(Vec::from)).await?).await?;
    symlink(ENGINE, folder.join(asset))?;
    fs_err::write(folder.join("SHA256SUMS"), format!("{}  {asset}\n", hex::encode(hash)))?;
    let store = Path::new("/nix/store");
    let maps = fs_err::read_to_string("/proc/self/maps")?;
    let roots = maps.lines().filter_map(|line| Path::new(line.split_ascii_whitespace().nth(5)?).strip_prefix(store).ok()?.iter().next());
    Ok(roots.collect::<BTreeSet<_>>().into_iter().map(|root| format!("--volume={0}:{0}:ro", store.join(root).display())).collect())
}

pub(crate) fn internet() -> impl Iterator<Item = (&'static str, OsString)> {
    ["https_proxy", "NO_PROXY", "SSL_CERT_FILE", "NETBIRD_TOKEN", "DIGITALOCEAN_TOKEN", "CLOUDFLARE_API_TOKEN"].into_iter().filter_map(|name| Some((name, env::var_os(name)?)))
}
