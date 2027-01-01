use core::fmt::Display;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::btree_map::{BTreeMap, Entry};
use std::io;
use std::process::Output;
use std::sync::{Arc, nonpoison};

use futures::{StreamExt, TryStreamExt, stream};
use russh::keys::PrivateKey;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;
use zirbana::reference::Address;
use zirbana::route::Ingress;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Capacity, Entrance, HostIdentity, IngressEntrancesItem, MachineConnection, MachineReference, NfsExport, PlaceOnItem, entrance, machine, nfs_export, ssh};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_docker::containers::events::{Action, ContainerEvent};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, DockerError, Host, Project};
use zirbana_docker_tests::{Call, Interception, Interruption, Outage, Proxy, SystemContainer, docker, events_during, machine_image};
use zirbana_faults::{Failpoint, Pause, Paused};
use zirbana_machine::Forward;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_ssh::authentication::public_key;
use zirbana_ssh::{Client, ClientConfig, host_keys::HostKeys};

use crate::support::containers::Containers;
use crate::support::fixtures::eventually;
use crate::support::{Invocation, Report, Running, WITHIN, interrupt_worker};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const EXPORTS: &str = "/var/lib/rancher/exports";

pub(crate) const DIRECT: &str = "$ZIRBANA_DB_URL";
pub(crate) const POOLED: &str = "$ZIRBANA_DB_POOL_URL";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
pub(crate) struct Machine {
    pub(crate) system: SystemContainer,
    #[deref]
    pub(crate) docker: Containers,
    pub(crate) host_key: String,
    login: Arc<PrivateKey>,
    proxy: Proxy,
    forwards: Mutex<BTreeMap<NonZero<u16>, Forward>>,
}

impl Machine {
    pub(super) fn new(system: SystemContainer, project: &Project, login: Arc<PrivateKey>) -> io::Result<Self> {
        let docker = Containers::of(&Docker::connect(Host::socket(&system.engine_socket())).map_err(io::Error::other)?, project);
        let host_key = system.exec(&["cut", "-d ", "-f1,2", "/etc/ssh/ssh_host_ed25519_key.pub"], "")?;
        let proxy = Proxy::at(&system.docker_socket(), &system.engine_socket())?;
        Ok(Self { system, docker, host_key, login, proxy, forwards: Mutex::default() })
    }

    pub(crate) fn name(&self) -> &str { &self.system.hostname }
    pub(crate) const fn address(&self) -> Ipv4Addr { self.system.address }
    pub(crate) fn handle(&self) -> zirbana_declarations::Machine { self.called(self.name()) }
    pub(crate) fn called(&self, name: &str) -> zirbana_declarations::Machine { machine(name, ssh(self.address().to_string())).connection(self.connection()) }
    pub(crate) fn impatient(&self) -> zirbana_declarations::Machine { self.supplied(ssh(self.address().to_string())) }
    pub(crate) fn supplied(&self, capacity: impl Into<Capacity>) -> zirbana_declarations::Machine { machine(self.name(), capacity).connection(self.connection().timeout("3s")) }
    pub(crate) fn entrance(&self) -> Entrance { entrance(self, self.address().to_string()) }
    pub(crate) fn exec(&self, command: &[&str]) -> io::Result<String> { self.system.exec(command, "") }

    pub(crate) async fn place(&self, path: &'static str, content: String) -> io::Result<()> {
        let system = self.system.clone();
        unblocked(move || system.exec(&["sh", "-c", r#"umask 077 && cat >"$0""#, path], &content).map(drop)).await
    }

    pub(crate) fn export(&self, folder: &str) -> io::Result<NfsExport> {
        const EXPORT: &str = r#"mkdir -p "$1$0" /etc/nfs.conf.d
            printf '[nfsd]\nlease-time=10\ngrace-time=10\n' >/etc/nfs.conf.d/lease.conf
            echo "$1 *(rw,fsid=0,no_root_squash,no_subtree_check)" >/etc/exports
            systemctl start nfs-server"#;
        load_module("nfsv4")?;
        self.exec(&["sh", "-ec", EXPORT, folder, EXPORTS])?;
        Ok(nfs_export(format!("{}:{folder}", self.address())))
    }

    pub(crate) fn supervises(&self, programs: usize) -> io::Result<()> {
        const PASSED: &str = r#"timeout 60 sh -c 'until [ "$(grep -o "\"restarts\":" "$0" | wc -l)" -ge "$1" ]; do sleep 0.2; done' "$@" 2>/dev/null"#;
        let records = EngineHome::System.path(Location::Store).join(self.project.to_string()).join("programs.json");
        self.exec(&["sh", "-c", PASSED, "sh", &records.display().to_string(), &programs.to_string()]).map(drop)
    }

    fn connection(&self) -> MachineConnection { MachineConnection::new().host(HostIdentity::host_key(&self.host_key)) }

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
    pub(crate) async fn publish(&self, listener: SocketAddr) -> Outcome<Forward> { Ok(zirbana_machine::Machine::from(self.connect().await?).expose(listener).await?) }

    async fn server(&self, port: NonZero<u16>) -> Outcome<(String, NonZero<u16>)> {
        let published = self.summaries().await?.into_iter().find_map(|container| {
            let published = container.ports?.into_iter().filter(|published| published.private_port == port.get()).find_map(|published| NonZero::new(published.public_port?))?;
            Some((container.id?, published))
        });
        published.ok_or_else(|| format!("no container of {} publishes port {port}", self.project).into())
    }

    // --- [INTERCEPTION]

    pub(crate) fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> { self.proxy.intercept(point, is_effect) }

    pub(crate) fn without_docker(&self) -> io::Result<Interception> { self.proxy.withdraw() }

    pub(crate) fn record(&self, is_selected: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> io::Result<(Interception, Arc<nonpoison::Mutex<Vec<Call>>>)> {
        let calls = Arc::<nonpoison::Mutex<Vec<Call>>>::default();
        let recorded = Arc::clone(&calls);
        let interception = self.intercept(&Failpoint::off(), move |call| {
            recorded.lock().extend(is_selected(call).then(|| call.clone()));
            false
        })?;
        Ok((interception, calls))
    }

    pub(crate) async fn killed(&self, command: &mut Command, point: &Arc<Failpoint>, is_moment: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> Outcome {
        let _interception = self.intercept(point, is_moment)?;
        command.start()?.dies_at(point).await
    }

    pub(crate) async fn kill_worker(&self, command: &mut Command, point: &Arc<Failpoint>, is_moment: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> Outcome {
        let _interception = self.intercept(point, is_moment)?;
        interrupt_worker(point, command).await?.ok_or_else(|| format!("{:?} ended before {point}", command.as_std().get_args().collect::<Vec<_>>()).into())
    }

    pub(crate) async fn hold(&self, command: &mut Command, pause: Pause, is_moment: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> Outcome<Held> {
        let interception = self.intercept(&pause.point, is_moment)?;
        let mut command = command.start()?;
        let paused = command.paused(pause).await?;
        Ok(Held { command, paused, interception })
    }

    // --- [OBSERVATIONS]

    pub(crate) fn browser(&self, host: &str) -> reqwest::ClientBuilder {
        reqwest::Client::builder().no_proxy().http1_only().tls_danger_accept_invalid_certs(true).resolve(host, (self.address(), Ingress::PRIVATE_HTTPS_PORT).into())
    }

    pub(crate) async fn served(&self, host: &str) -> reqwest::Result<String> {
        let browser = self.browser(host).timeout(Duration::from_secs(5)).build()?;
        browser.get(private_url(host, "/")).send().await?.error_for_status()?.text().await
    }

    pub(crate) async fn visit(&self, host: &str) -> reqwest::Result<String> {
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
        client.get(format!("http://{}:{}/", self.address(), Ingress::HTTP_PORT)).header(http::header::HOST, host).send().await?.error_for_status()?.text().await
    }

    pub(crate) async fn query(&self, database: &str, statement: &str) -> Outcome<String> {
        let (server, _) = self.server(PORT).await?;
        let psql = ["docker", "exec", "--interactive", &server, "psql", "--username", ADMINISTRATOR, "--dbname", database, "-XAtq", "--set=ON_ERROR_STOP=1"];
        Ok(self.system.exec(&psql, statement)?)
    }

    pub(crate) async fn holds(&self, database: &str, condition: &str) -> Outcome {
        let answer = self.query(database, &format!("SELECT {condition}")).await?;
        Ok((answer == "t").ok_or_else(|| format!("{condition} in {database} on {}: {answer:?}", self.name()))?)
    }

    pub(crate) async fn until(&self, database: &str, condition: &str) -> Outcome { eventually(async || self.holds(database, condition).await).await }
    pub(crate) async fn read(&self, container: &str, path: &str) -> Outcome<String> { self.run(container, &["cat", path]).await }

    pub(crate) fn reaches(&self, address: impl Display) -> bool {
        const DIAL: &str = r#"exec 3<>"/dev/tcp/${0%:*}/${0##*:}""#;
        self.exec(&["timeout", "5", "bash", "-c", DIAL, &address.to_string()]).is_ok()
    }

    pub(crate) fn state_of(&self, unit: &str, property: &str) -> io::Result<String> { self.exec(&["systemctl", "show", &format!("--property={property}"), "--value", unit]) }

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

places!(IngressEntrancesItem, MachineReference, PlaceOnItem, zirbana_declarations::Machine);

#[must_use]
pub(crate) struct Held {
    pub(crate) command: Running,
    paused: Paused,
    interception: Interception,
}

impl Held {
    pub(crate) fn resume(self) -> (Running, Interception) {
        self.paused.resume();
        (self.command, self.interception)
    }

    pub(crate) async fn ended(self, limit: Duration) -> Outcome<Output> {
        let (command, _passing) = self.resume();
        command.ended(limit).await
    }

    pub(crate) async fn report(self) -> Outcome<Report> { Report::read(&self.ended(WITHIN).await?) }
}

#[must_use]
pub(crate) struct Interrupted(Interruption);

impl Interrupted {
    pub(crate) async fn end(self) -> io::Result<()> { unblocked(|| self.0.end()).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATIONS]

impl Containers {
    pub(crate) async fn running(&self) -> Outcome<BTreeMap<String, String>> {
        let prefix = self.project.container_name("");
        let named = self.started().await?.into_iter().map(|held| {
            let name = names(&held).next()?.trim_start_matches(&prefix).to_owned();
            Some((name, held.id?))
        });
        Ok(named.collect::<Option<_>>().ok_or("Docker omitted a container's name or ID")?)
    }

    pub(crate) async fn psql(&self, component: impl AsRef<str>, url: &str, statement: &str) -> Outcome<String> {
        let (container, ask) = (self.copy(component).await?, format!(r#"PGCONNECT_TIMEOUT=10 exec psql "{url}" -XAtq --set=ON_ERROR_STOP=1 --command "$0""#));
        match self.commands(&container).exec(["sh", "-c", &ask, statement]).await {
            Err(DockerError::Exited { source, .. }) => Err(source.diagnostic.into()),
            answer => Ok(String::from_utf8(answer?)?.trim().to_owned()),
        }
    }

    pub(crate) async fn changes<T>(&self, work: impl Future<Output = Outcome<T>>) -> Outcome<(T, Vec<ContainerEvent>)> {
        let (done, mut events) = events_during(self, work).await?;
        events.retain(|event| !matches!(event.action, Action::Healthy | Action::Unhealthy));
        Ok((done?, events))
    }
}

pub(crate) async fn copies(machines: &[&Machine], process: &str) -> Outcome<Vec<usize>> {
    let process = process.parse::<Address>()?;
    let counting = stream::iter(machines).then(async |machine| Ok(machine.components().await?.keys().filter(|component| process.contains(component)).count()));
    counting.try_collect().await
}

pub(crate) fn private_url(host: &str, path: &str) -> String { format!("https://{host}:{}{path}", Ingress::PRIVATE_HTTPS_PORT) }

// --- [MOMENTS]

pub(crate) const fn awaits_a_task(call: &Call) -> bool { matches!(call, Call::Wait { is_removal: false, .. }) }
pub(crate) const fn creates_a_component(call: &Call) -> bool { matches!(call, Call::Create { name: Some(_) }) }

// --- [HOST]

pub(crate) async fn unblocked<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> { spawn_blocking(work).await.map_err(io::Error::other).flatten() }

pub(super) fn load_module(name: &str) -> io::Result<()> {
    let image = machine_image()?;
    docker(&["run", "--rm", "--privileged", "--pid=host", "--entrypoint=nsenter", &image, "--target=1", "--mount", "--", "modprobe", name], "").map(drop)
}
