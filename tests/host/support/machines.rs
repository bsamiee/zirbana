use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::btree_map::{BTreeMap, Entry};
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock, nonpoison};

use hyper::{Method, Uri};
use russh::keys::PrivateKey;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;
use tokio_util::task::AbortOnDropHandle;
use zirbana::route::Ingress;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{BuilderMachineMachine, HostIdentity, IngressEntrancesItem, MachineConnection, PlaceOnItem, SubnetMachinesItem, machine, ssh};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_docker::{Docker, Host, Project};
use zirbana_docker_tests::{Interruption, Outage, SystemContainer, docker, machine_image};
use zirbana_faults::{Failpoint, Fault, wire};
use zirbana_filesystem::existing;
use zirbana_machine::Forward;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_ssh::authentication::public_key;
use zirbana_ssh::{Client, ClientConfig, host_keys::HostKeys};

use crate::support::containers::Containers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
pub(crate) struct Machine {
    pub(crate) system: SystemContainer,
    #[deref]
    pub(crate) docker: Containers,
    pub(crate) host_key: String,
    login: Arc<PrivateKey>,
    relay: Relay,
    forwards: Mutex<BTreeMap<NonZero<u16>, Forward>>,
}

impl Machine {
    pub(super) fn new(system: SystemContainer, project: &Project, login: Arc<PrivateKey>) -> io::Result<Self> {
        let docker = Containers::of(&Docker::connect(Host::socket(&system.engine_socket())).map_err(io::Error::other)?, project);
        let host_key = system.exec(&["cut", "-d ", "-f1,2", "/etc/ssh/ssh_host_ed25519_key.pub"], "")?;
        let relay = Relay::start(system.docker_socket().into(), system.engine_socket().into())?;
        Ok(Self { system, docker, host_key, login, relay, forwards: Mutex::default() })
    }

    pub(crate) fn name(&self) -> &str { &self.system.hostname }

    pub(crate) const fn address(&self) -> Ipv4Addr { self.system.address }

    pub(crate) fn handle(&self) -> zirbana_declarations::Machine {
        machine(self.name(), ssh(self.address().to_string())).connection(MachineConnection::new().host(HostIdentity::host_key(&self.host_key)))
    }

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
        let records = EngineHome::System.path(Location::Store).join(self.project.to_string()).join("programs.json");
        self.exec(&["sh", "-c", PASSED, "sh", &records.display().to_string(), &programs.to_string()]).map(drop)
    }

    // --- [CONNECTIONS]

    pub(crate) async fn connect(&self) -> Outcome<Client> {
        let trust = HostKeys { keys: vec![public_key(&self.host_key)?], .. };
        Ok(Client::open(ClientConfig { host: self.address().to_string().into(), user: "root".into(), auth: PrivateKey::clone(&self.login).into(), trust, .. }).await?)
    }

    pub(crate) async fn forward(&self, port: NonZero<u16>) -> Outcome<NonZero<u16>> {
        let local = match self.forwards.lock().await.entry(port) {
            Entry::Occupied(forward) => forward.get().address,
            Entry::Vacant(place) => place.insert(zirbana_machine::Machine::from(self.connect().await?).forward(SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()))).await?).address,
        };
        Ok(local.port().try_into()?)
    }

    pub(crate) async fn reach(&self, port: NonZero<u16>) -> Outcome<NonZero<u16>> { self.forward(self.server(port).await?.1).await }

    async fn server(&self, port: NonZero<u16>) -> Outcome<(String, NonZero<u16>)> {
        let published = self.summaries().await?.into_iter().find_map(|container| {
            let published = container.ports?.into_iter().filter(|published| published.private_port == port.get()).find_map(|published| NonZero::new(published.public_port?))?;
            Some((container.id?, published))
        });
        published.ok_or_else(|| format!("no container of {} publishes port {port}", self.project).into())
    }

    pub(crate) async fn publish(&self, listener: SocketAddr) -> Outcome<Forward> { Ok(zirbana_machine::Machine::from(self.connect().await?).expose(listener).await?) }

    // --- [INTERCEPTION]

    pub(crate) fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> {
        self.relay.intercept(point, is_effect)
    }

    pub(crate) async fn killed(&self, mut program: Command, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> Outcome {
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

    pub(crate) async fn query(&self, database: &str, statement: &str) -> Outcome<String> {
        let (server, _) = self.server(PORT).await?;
        let psql = ["docker", "exec", "--interactive", &server, "psql", "--username", ADMINISTRATOR, "--dbname", database, "-XAtq", "--set=ON_ERROR_STOP=1"];
        Ok(self.system.exec(&psql, statement)?)
    }

    pub(crate) async fn read(&self, container: &str, path: &str) -> Outcome<String> { self.run(container, &["cat", path]).await }

    pub(crate) async fn copy(&self, process: &str) -> Outcome<String> { self.newest(process).await?.ok_or_else(|| format!("{process} does not run on {}", self.name()).into()) }

    pub(crate) async fn events(&self, since: Duration) -> io::Result<String> {
        const EVENTS: [&str; 9] = ["create", "start", "update", "extract-to-dir", "kill", "die", "destroy", "connect", "disconnect"];
        const EVENT: &str = r#"{{.TimeNano}} {{.Action}} {{index .Actor.Attributes "name"}} {{index .Actor.Attributes "container"}}"#;
        let system = self.system.clone();
        let (since, chosen) = (format!("--since={}s", since.as_secs()), EVENTS.map(|event| format!("--filter=event={event}")));
        let command = ["docker", "events", "--until=0s", "--format", EVENT, since.as_str()].into_iter().chain(chosen.iter().map(String::as_str)).map(str::to_owned).collect::<Vec<_>>();
        unblocked(move || system.exec(&command.iter().map(String::as_str).collect::<Vec<_>>(), "")).await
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

macro_rules! places {
    ($($place:ty),+ $(,)?) => {$(
        impl From<&Machine> for $place {
            fn from(machine: &Machine) -> Self { machine.handle().into() }
        }
    )+};
}

places!(BuilderMachineMachine, IngressEntrancesItem, PlaceOnItem, SubnetMachinesItem, zirbana_declarations::Machine);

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

pub(crate) fn private_url(host: &str, path: &str) -> String { format!("https://{host}:{}{path}", Ingress::PRIVATE_HTTPS_PORT) }

// --- [MOMENTS]

pub(crate) fn names_a_container(uri: &Uri) -> bool { uri.query().is_some_and(|query| query.split('&').any(|field| field.starts_with("name="))) }

pub(crate) fn creates_a_network(method: &Method, uri: &Uri) -> bool { *method == Method::POST && uri.path().ends_with("/networks/create") }

pub(crate) fn creates_a_component(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/containers/create") && names_a_container(uri) }

pub(crate) fn starts_a_container(_: &Method, uri: &Uri) -> bool { uri.path().contains("/containers/") && uri.path().ends_with("/start") }

pub(crate) fn writes_the_routes(method: &Method, uri: &Uri) -> bool { *method == Method::PUT && uri.path().ends_with("/archive") }

// --- [KERNEL]

pub(super) fn load_module(name: &str) -> io::Result<()> {
    let image = machine_image()?;
    docker(&["run", "--rm", "--privileged", "--pid=host", "--entrypoint=nsenter", &image, "--target=1", "--mount", "--", "modprobe", name], "").map(drop)
}

// --- [RELAYS]

pub(super) async fn unblocked<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> { spawn_blocking(work).await.map_err(io::Error::other).flatten() }

pub(super) fn beside<T>(start: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    static BESIDE: OnceLock<Runtime> = OnceLock::new();
    let _context = BESIDE.get_or_try_init(|| Builder::new_multi_thread().worker_threads(1).enable_all().build())?.enter();
    start()
}
