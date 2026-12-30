use core::cmp::Reverse;
use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, OnceLock, nonpoison};
use std::{env, io};

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use bollard::models::ExecConfig;
use futures::FutureExt;
use hyper::{Method, Uri};
use russh::keys::PrivateKey;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;
use tokio_util::task::AbortOnDropHandle;
use zirbana::reference::Address;
use zirbana::route::Ingress;
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_docker::{Docker, Host, Project};
use zirbana_docker_tests::{Interruption, Outage, SystemContainer, docker};
use zirbana_faults::{Failpoint, Fault, wire};
use zirbana_filesystem::existing;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_ssh::authentication::public_key;
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::{Client, ClientConfig, Endpoint, forwarding::Forward};

use crate::support::{changes, running, unique};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Machine {
    pub(crate) system: SystemContainer,
    pub(crate) docker: Docker,
    pub(crate) host_key: String,
    project: Project,
    login: Arc<PrivateKey>,
    relay: Relay,
    forwards: Mutex<BTreeMap<NonZero<u16>, Forward<SocketAddr>>>,
}

impl Machine {
    pub(super) fn new(system: SystemContainer, project: Project, login: Arc<PrivateKey>) -> io::Result<Self> {
        let docker = Docker::connect(Host::socket(&system.engine_socket())).map_err(io::Error::other)?;
        let host_key = system.exec(&["cut", "-d ", "-f1,2", "/etc/ssh/ssh_host_ed25519_key.pub"], "")?;
        let relay = Relay::start(system.docker_socket().into(), system.engine_socket().into())?;
        Ok(Self { system, docker, host_key, project, login, relay, forwards: Mutex::default() })
    }

    pub(crate) fn name(&self) -> &str { &self.system.hostname }

    pub(crate) const fn address(&self) -> Ipv4Addr { self.system.address }

    pub(crate) fn declaration(&self) -> Value {
        json!({ "id": format!("machine:{}", self.name()), "capacity": { "ssh": { "host": self.address() } }, "connection": { "host": { "hostKey": self.host_key } } })
    }

    pub(crate) fn exec(&self, command: &[&str]) -> io::Result<String> { self.system.exec(command, "") }

    pub(crate) async fn place(&self, path: &'static str, content: String) -> io::Result<()> {
        let system = self.system.clone();
        unblocked(move || system.exec(&["sh", "-c", r#"umask 077 && cat >"$0""#, path], &content).map(drop)).await
    }

    pub(crate) fn export(&self, folder: &str) -> io::Result<()> {
        const EXPORT: &str = r#"root=/var/lib/rancher/exports
            mkdir -p "$0" "$root$0" /etc/nfs.conf.d
            mount --bind "$root$0" "$0"
            printf '[nfsd]\nlease-time=10\ngrace-time=10\n' >/etc/nfs.conf.d/lease.conf
            echo "$root *(rw,fsid=0,no_root_squash,no_subtree_check)" >/etc/exports
            systemctl start nfs-server"#;
        load_module("nfsv4")?;
        self.exec(&["sh", "-ec", EXPORT, folder]).map(drop)
    }

    pub(crate) fn supervises(&self, programs: usize) -> io::Result<()> {
        const PASSED: &str = r#"timeout 60 sh -c 'until [ "$(grep -o "\"restarts\":" "$0" | wc -l)" -ge "$1" ]; do sleep 0.2; done' "$@" 2>/dev/null"#;
        let records = EngineHome::System.path(Location::Directory(Directory::Store)).join(self.project.to_string()).join("programs.json");
        self.exec(&["sh", "-c", PASSED, "sh", &records.display().to_string(), &programs.to_string()]).map(drop)
    }

    // --- [CONNECTIONS]

    pub(crate) async fn connect(&self) -> Result<Client, Box<dyn Error>> {
        let trust = Trust::Keys(HostKeys { keys: vec![public_key(&self.host_key)?], .. });
        Ok(Client::open(ClientConfig { host: self.address().to_string().into(), user: "root".into(), auth: PrivateKey::clone(&self.login).into(), trust, .. }).await?)
    }

    pub(crate) async fn forward(&self, port: NonZero<u16>) -> Result<NonZero<u16>, Box<dyn Error>> {
        let mut forwards = self.forwards.lock().await;
        let forward = match forwards.remove(&port).filter(|forward| forward.ended().now_or_never().is_none()) {
            Some(forward) => forward,
            None => self.connect().await?.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())).into()).await?,
        };
        let local = forward.address().port().try_into()?;
        forwards.insert(port, forward);
        Ok(local)
    }

    pub(crate) async fn reach(&self, port: NonZero<u16>) -> Result<NonZero<u16>, Box<dyn Error>> { self.forward(self.server(port).await?.1).await }

    async fn server(&self, port: NonZero<u16>) -> Result<(String, NonZero<u16>), Box<dyn Error>> {
        let published = self.docker.project_containers(&self.project).await?.into_iter().find_map(|container| {
            let published = container.ports?.into_iter().filter(|published| published.private_port == port.get()).find_map(|published| NonZero::new(published.public_port?))?;
            Some((container.id?, published))
        });
        published.ok_or_else(|| format!("no container of {} publishes port {port}", self.project).into())
    }

    pub(crate) async fn publish(&self, listener: SocketAddr) -> Result<Forward<Endpoint>, Box<dyn Error>> {
        Ok(self.connect().await?.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into()).await?.forward(listener.into()))
    }

    // --- [INTERCEPTION]

    pub(crate) fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> {
        self.relay.intercept(point, is_effect)
    }

    pub(crate) async fn killed(&self, mut program: Command, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> Result<(), Box<dyn Error>> {
        let point = Fault::CrashAfter.at(0);
        let _interception = self.intercept(&point, is_effect)?;
        match point.run(program.output()).await {
            None => Ok(()),
            Some(ended) => Err(format!("the program ended before {point}: {:?}", ended?).into()),
        }
    }

    pub(crate) fn without_docker(&self) -> io::Result<Interception> {
        self.relay.withdraw()?;
        Ok(Interception(self.relay.clone()))
    }

    // --- [OBSERVATIONS]

    pub(crate) fn browser(&self, host: &str) -> reqwest::ClientBuilder {
        reqwest::Client::builder().no_proxy().http1_only().tls_danger_accept_invalid_certs(true).resolve(host, (self.address(), Ingress::PRIVATE_HTTPS_PORT).into())
    }

    pub(crate) async fn served(&self, host: &str) -> reqwest::Result<String> {
        let browser = self.browser(host).timeout(Duration::from_secs(5)).build()?;
        browser.get(private_url(host, "/")).send().await?.error_for_status()?.text().await
    }

    pub(crate) async fn visit(&self, port: u16, host: &str) -> reqwest::Result<String> {
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
        client.get(format!("http://{}:{port}/", self.address())).header(http::header::HOST, host).send().await?.error_for_status()?.text().await
    }

    pub(crate) async fn query(&self, database: &str, statement: &str) -> Result<String, Box<dyn Error>> {
        let (server, _) = self.server(PORT).await?;
        let psql = ["docker", "exec", "--interactive", &server, "psql", "--username", ADMINISTRATOR, "--dbname", database, "-XAtq", "--set=ON_ERROR_STOP=1"];
        Ok(self.system.exec(&psql, statement)?)
    }

    pub(crate) async fn read(&self, container: &str, path: &str) -> Result<String, Box<dyn Error>> { self.run(container, &["cat", path]).await }

    pub(crate) async fn run(&self, container: &str, command: &[&str]) -> Result<String, Box<dyn Error>> {
        let cmd = command.iter().map(|&word| word.to_owned()).collect();
        Ok(String::from_utf8(self.docker.output(container, ExecConfig { cmd: Some(cmd), ..ExecConfig::default() }).await?)?)
    }

    pub(crate) async fn components(&self) -> Result<BTreeMap<Address, String>, Box<dyn Error>> {
        let containers = self.docker.project_containers(&self.project).await?.into_iter().filter(|container| container.state == Some(RUNNING));
        Ok(containers.filter_map(|container| Some(((&Component::read(container.labels.as_ref())?).into(), container.id?))).collect())
    }

    pub(crate) async fn copy(&self, process: &str) -> Result<String, Box<dyn Error>> {
        newest_copy(&self.docker, &self.project, process).await?.ok_or_else(|| format!("{process} does not run on {}", self.name()).into())
    }

    pub(crate) async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> { running(&self.docker, &self.project).await }

    pub(crate) async fn volumes(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let (listed, complete) = self.docker.volume_inventory(HashMap::new()).await?;
        complete.ok_or("Docker returned an incomplete volume inventory")?;
        let prefix = self.project.container_name("");
        let owned = listed.into_iter().filter(|volume| volume.name.starts_with(&prefix) || self.project.owns(Some(&volume.labels)));
        Ok(owned.map(|volume| volume.name).collect())
    }

    pub(crate) async fn events(&self, since: Duration) -> io::Result<String> {
        const EVENTS: [&str; 9] = ["create", "start", "update", "extract-to-dir", "kill", "die", "destroy", "connect", "disconnect"];
        const EVENT: &str = r#"{{.TimeNano}} {{.Action}} {{index .Actor.Attributes "name"}} {{index .Actor.Attributes "container"}}"#;
        let system = self.system.clone();
        let (since, chosen) = (format!("--since={}s", since.as_secs()), EVENTS.map(|event| format!("--filter=event={event}")));
        let command = ["docker", "events", "--until=0s", "--format", EVENT, since.as_str()].into_iter().chain(chosen.iter().map(String::as_str)).map(str::to_owned).collect::<Vec<_>>();
        unblocked(move || system.exec(&command.iter().map(String::as_str).collect::<Vec<_>>(), "")).await
    }

    pub(crate) async fn changes<T>(&self, work: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> {
        changes(&self.docker, &self.project, &unique("events"), work).await
    }

    // --- [OUTAGES]

    pub(crate) async fn interrupt(&self, outage: Outage) -> io::Result<Interrupted> {
        let system = self.system.clone();
        unblocked(move || system.interrupt(outage)).await.map(Interrupted)
    }

    pub(crate) async fn reboot(&self) -> io::Result<()> {
        let system = self.system.clone();
        unblocked(move || system.reboot()).await
    }
}

#[derive(Clone)]
pub(super) struct Relay {
    socket: Arc<Path>,
    upstream: Arc<Path>,
    serving: Arc<nonpoison::Mutex<Option<AbortOnDropHandle<io::Result<()>>>>>,
}

impl Relay {
    pub(super) fn start(socket: Arc<Path>, upstream: Arc<Path>) -> io::Result<Self> {
        let relay = Self { socket, upstream, serving: Arc::default() };
        relay.serve(wire::relay)?;
        Ok(relay)
    }

    pub(super) fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> {
        self.serve(|socket, upstream| wire::http(socket, upstream, point, is_effect))?;
        Ok(Interception(self.clone()))
    }

    fn serve(&self, start: impl FnOnce(&Path, &Path) -> io::Result<AbortOnDropHandle<io::Result<()>>>) -> io::Result<()> {
        self.withdraw()?;
        *self.serving.lock() = Some(beside(|| start(&self.socket, &self.upstream))?);
        Ok(())
    }

    fn withdraw(&self) -> io::Result<()> {
        drop(self.serving.lock().take());
        existing(fs_err::remove_file(&self.socket)).map(drop)
    }
}

#[must_use]
pub(crate) struct Interrupted(Interruption);

impl Interrupted {
    pub(crate) async fn end(self) -> io::Result<()> { unblocked(|| self.0.end()).await }
}

#[must_use]
pub(crate) struct Interception(Relay);

impl Drop for Interception {
    fn drop(&mut self) { drop(self.0.serve(wire::relay)); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn newest_copy(docker: &Docker, project: &Project, process: &str) -> Result<Option<String>, Box<dyn Error>> {
    let process = process.parse::<Address>()?;
    let running = docker.project_containers(project).await?.into_iter().filter(|container| container.state == Some(RUNNING));
    let copies = running.filter(|container| Component::read(container.labels.as_ref()).is_some_and(|component| process.contains(&Address::from(&component))));
    Ok(copies.min_by_key(|container| Reverse(container.created)).and_then(|container| container.id))
}

pub(crate) fn private_url(host: &str, path: &str) -> String { format!("https://{host}:{}{path}", Ingress::PRIVATE_HTTPS_PORT) }

// --- [MOMENTS]

pub(crate) fn names_a_container(uri: &Uri) -> bool { uri.query().is_some_and(|query| query.split('&').any(|field| field.starts_with("name="))) }

pub(crate) fn creates_a_network(method: &Method, uri: &Uri) -> bool { *method == Method::POST && uri.path().ends_with("/networks/create") }

pub(crate) fn creates_a_component(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/containers/create") && names_a_container(uri) }

pub(crate) fn starts_a_container(_: &Method, uri: &Uri) -> bool { uri.path().contains("/containers/") && uri.path().ends_with("/start") }

pub(crate) fn writes_the_routes(method: &Method, uri: &Uri) -> bool { *method == Method::PUT && uri.path().ends_with("/archive") }

// --- [KERNEL]

pub(super) fn load_module(name: &str) -> io::Result<()> {
    let image = env::var("ZIRBANA_TESTS_MACHINE").map_err(io::Error::other)?;
    docker(&["run", "--rm", "--privileged", "--pid=host", "--entrypoint=nsenter", &image, "--target=1", "--mount", "--", "modprobe", name], "").map(drop)
}

// --- [RELAYS]

pub(super) async fn unblocked<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> { spawn_blocking(work).await.map_err(io::Error::other).flatten() }

pub(super) fn beside<T>(start: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    static BESIDE: OnceLock<Runtime> = OnceLock::new();
    let _context = BESIDE.get_or_try_init(|| Builder::new_multi_thread().worker_threads(1).enable_all().build())?.enter();
    start()
}
