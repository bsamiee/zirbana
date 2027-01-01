use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::{net::TcpStream, sync::Arc};

use async_trait::async_trait;
use http::StatusCode;
use secrecy::SecretSlice;
use zirbana_docker::{Docker, DockerError, Namespace, Project, ProjectClient};
use zirbana_docker_tests::{docker, engine_socket, image, unique_name};
use zirbana_faults::Failpoint;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Backend, HealthRequest, Host, Http, Proxies, Proxy, Revision, Route, RouteError};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DIRECTORY: &str = "/routes";
pub(crate) const WITHIN: Duration = Duration::from_secs(30);

pub(crate) const HTTP: EntryPoint<'static> = EntryPoint { name: "web", port: 80, read_timeout: Some(Duration::from_secs(3)), .. };
pub(crate) const CALLS: EntryPoint<'static> = EntryPoint { name: "calls", port: 9000, .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Interruptible {
    pub container: Container,
    pub address: String,
    pub point: Option<Arc<Failpoint>>,
}

impl Interruptible {
    pub(crate) fn exec(&self, script: &str) -> io::Result<String> { docker(&["exec", &self.container.id, "sh", "-c", script], "") }

    async fn call<T>(&self, effect: impl Future<Output = Result<T, RouteError>> + Send) -> Result<T, RouteError> {
        match &self.point {
            Some(point) => point.call(effect, || RouteError::Unanswered { within: Duration::ZERO }).await,
            None => effect.await,
        }
    }
}

#[async_trait]
impl Host for Interruptible {
    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { self.call(self.container.read(path)).await }
    async fn write(&self, files: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError> { self.call(self.container.write(files)).await }
    async fn restart_with(&self, files: &BTreeMap<String, SecretSlice<u8>>) -> Result<(), RouteError> { self.call(self.container.restart_with(files)).await }
    async fn get(&self, urls: &[String]) -> Result<Vec<u8>, RouteError> { self.call(self.container.get(urls)).await }
    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> { self.call(self.container.check(requests)).await }
    async fn log(&self) -> Result<Vec<u8>, RouteError> { self.call(self.container.log()).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(crate) fn connect() -> Result<ProjectClient, DockerError> {
    let project = Project::new(Namespace::new(env!("CARGO_PKG_NAME")), "proxies");
    Ok(Docker::connect(zirbana_docker::Host::socket(engine_socket()?))?.project(&project, NonZero::<usize>::MIN))
}

pub(crate) fn create_network() -> io::Result<String> {
    let name = unique_name(env!("CARGO_PKG_NAME"))?;
    docker(&["network", "create", &name], "")?;
    Ok(name)
}

pub(crate) fn start_container(network: &str, arguments: &[&str]) -> io::Result<(String, String)> {
    let name = unique_name(env!("CARGO_PKG_NAME"))?;
    docker(&[&["run", "--detach", "--name", &name, "--network", network], arguments].concat(), "")?;
    let address = docker(&["inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &name], "")?;
    Ok((name, address))
}

pub(crate) fn start_backends(network: &str) -> Result<(String, [SocketAddr; 6]), Box<dyn Error>> {
    const LISTEN: &str = r#"for port in $(seq 8001 8006); do nc -lk -p "$port" -e sh -c "$ANSWER" sh "$(hostname -i):$port" & done; wait"#;
    const ANSWER: &str = r#"ANSWER=read -r method _
        while read -r line && [ ${#line} -gt 1 ]; do :; done
        [ "$method" = GET ] || read -r line
        printf "HTTP/1.1 200 OK\r\ncontent-length: ${#1}\r\nconnection: close\r\n\r\n$1""#;
    let (container, address) = start_container(network, &["--env", ANSWER, "--entrypoint", "sh", &image("traefik")?, "-c", LISTEN])?;
    let address = address.parse::<IpAddr>()?;
    Ok((container, [8001, 8002, 8003, 8004, 8005, 8006].map(|port| (address, port).into())))
}

// --- [PROXIES]

pub(crate) async fn start_proxy(docker: &ProjectClient, network: &str, options: &[&str], arguments: impl Iterator<Item = String>) -> Result<Proxy<Interruptible>, Box<dyn Error>> {
    let (image, start, arguments) = (image("traefik")?, format!("mkdir -p {DIRECTORY} && exec traefik \"$@\""), arguments.collect::<Vec<_>>());
    let command = ["--entrypoint", "sh", &image, "-c", &start, "traefik"].into_iter().chain(arguments.iter().map(String::as_str));
    let (id, address) = start_container(network, &options.iter().copied().chain(command).collect::<Vec<_>>())?;
    let container = Container { docker: docker.clone(), id };
    let proxy = Proxy { host: Interruptible { container, address, point: None }, directory: DIRECTORY.to_owned(), .. };
    proxy.answering(WITHIN).await?;
    Ok(proxy)
}

pub(crate) async fn start_published_proxy(engine: &ProjectClient, network: &str) -> Result<(Proxy<Interruptible>, String), Box<dyn Error>> {
    let startup = Startup { directory: DIRECTORY, entry_points: &[HTTP, CALLS], .. };
    let proxy = start_proxy(engine, network, &["--publish", "127.0.0.1::80"], startup.arguments()).await?;
    let address = docker(&["port", &proxy.host.container.id, "80/tcp"], "")?;
    Ok((proxy, address))
}

pub(crate) async fn start_proxy_with_backends(engine: &ProjectClient) -> Result<(Proxies<'static, String, Interruptible>, String, [SocketAddr; 6]), Box<dyn Error>> {
    let network = create_network()?;
    let (_, backends) = start_backends(&network)?;
    let (proxy, address) = start_published_proxy(engine, &network).await?;
    Ok((grouped([("web", proxy)]), address, backends))
}

pub(crate) fn grouped<const COUNT: usize>(proxies: [(&str, Proxy<Interruptible>); COUNT]) -> Proxies<'static, String, Interruptible> {
    Proxies { members: proxies.map(|(name, proxy)| (name.to_owned(), proxy)).into(), loads_within: WITHIN, .. }
}

pub(crate) fn interrupted(proxy: &Proxy<Interruptible>, point: &Arc<Failpoint>) -> Proxy<Interruptible> {
    Proxy { host: Interruptible { point: Some(Arc::clone(point)), ..proxy.host.clone() }, ..proxy.clone() }
}

// --- [REQUESTS]

pub(crate) fn route_to(host: &str, path: &str, backend: SocketAddr) -> Route {
    let revisions = BTreeMap::from([("v1".to_owned(), Revision { backends: [Backend { endpoint: backend.into(), .. }].into(), .. })]);
    Route { entry_point: HTTP.into(), http: Some(Http { host: Some(host.to_owned()), path: Some(path.to_owned()), .. }), revisions }
}

pub(crate) fn exchange(peer: &str, port: u16, request: &str) -> String { format!(r#"nc "{peer}" {port} -e sh -c "printf '{request}'; cat >&9" 9>&1"#) }

pub(crate) fn get_backend(proxy: &str, host: &str, path: &str) -> io::Result<Option<SocketAddr>> {
    let mut stream = TcpStream::connect(proxy)?;
    write!(stream, "GET {path} HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n\r\n")?;
    read_backend(stream)
}

pub(crate) fn read_backend(mut stream: TcpStream) -> io::Result<Option<SocketAddr>> {
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer.lines().last().and_then(|backend| backend.parse().ok()))
}
