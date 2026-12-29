use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::{net::TcpStream, sync::Arc};

use async_trait::async_trait;
use http::StatusCode;
use zirbana_docker::{Docker, DockerError, Namespace};
use zirbana_docker_tests::{docker, engine_socket, image, unique_name};
use zirbana_faults::Line;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, HealthRequest, Host, Proxy, Route, RouteError};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DIRECTORY: &str = "/routes";
pub(crate) const WITHIN: Duration = Duration::from_secs(30);
const HTTP: EntryPoint<'static> = EntryPoint { name: "web", port: 80, read_timeout: Some(Duration::from_secs(3)), .. };

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [HOST]

#[derive(Debug, Clone)]
pub(crate) struct Interruptible<'docker> {
    pub container: Container<'docker>,
    pub address: String,
    pub line: Option<Arc<Line>>,
}

impl Interruptible<'_> {
    pub(crate) fn exec(&self, script: &str) -> io::Result<String> { docker(&["exec", &self.container.id, "sh", "-c", script], "") }

    async fn call<T>(&self, effect: impl Future<Output = Result<T, RouteError>> + Send) -> Result<T, RouteError> {
        match &self.line {
            Some(line) => line.call(effect, || RouteError::Unanswered { within: Duration::ZERO }).await,
            None => effect.await,
        }
    }
}

#[async_trait]
impl Host for Interruptible<'_> {
    type Error = RouteError;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { self.call(self.container.read(path)).await }

    async fn write(&self, files: &BTreeMap<String, Option<Vec<u8>>>) -> Result<(), RouteError> { self.call(self.container.write(files)).await }

    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError> { self.call(self.container.get(url)).await }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> { self.call(self.container.check(requests)).await }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, RouteError> { self.call(self.container.peers()).await }

    async fn log(&self) -> Result<Vec<u8>, RouteError> { self.call(self.container.log()).await }
}

pub(crate) fn interrupted<'docker>(proxy: &Proxy<Interruptible<'docker>>, line: &Arc<Line>) -> Proxy<Interruptible<'docker>> {
    Proxy { host: Interruptible { line: Some(Arc::clone(line)), ..proxy.host.clone() }, ..proxy.clone() }
}

// --- [CONTAINERS]

pub(crate) fn connect() -> Result<Docker, DockerError> { Docker::connect(zirbana_docker::Host::socket(engine_socket()?)) }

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

pub(crate) async fn start_proxy<'docker>(docker: &'docker Docker, network: &str, options: &[&str], arguments: impl Iterator<Item = String>) -> Result<Proxy<Interruptible<'docker>>, Box<dyn Error>> {
    let (image, start, arguments) = (image("traefik")?, format!("mkdir -p {DIRECTORY} && exec traefik \"$@\""), arguments.collect::<Vec<_>>());
    let command = ["--entrypoint", "sh", &image, "-c", &start, "traefik"].into_iter().chain(arguments.iter().map(String::as_str));
    let (id, address) = start_container(network, &options.iter().copied().chain(command).collect::<Vec<_>>())?;
    let container = Container { docker, namespace: Namespace::new(env!("CARGO_PKG_NAME")), id, concurrency: NonZero::<usize>::MIN };
    let proxy = Proxy { host: Interruptible { container, address, line: None }, administration: Administration { .. }, directory: DIRECTORY.to_owned() };
    proxy.answering(WITHIN).await?;
    Ok(proxy)
}

pub(crate) async fn start_proxy_with_backends(engine: &Docker) -> Result<(Proxy<Interruptible<'_>>, String, [SocketAddr; 6]), Box<dyn Error>> {
    const LISTEN: &str = r#"for port in $(seq 8001 8006); do nc -lk -p "$port" -e sh -c "$ANSWER" sh "$(hostname -i):$port" & done; wait"#;
    const ANSWER: &str = r#"ANSWER=read -r method _
        while read -r line && [ ${#line} -gt 1 ]; do :; done
        [ "$method" = GET ] || read -r line
        printf "HTTP/1.1 200 OK\r\ncontent-length: ${#1}\r\nconnection: close\r\n\r\n$1""#;
    let network = create_network()?;
    let backends: IpAddr = start_container(&network, &["--env", ANSWER, "--entrypoint", "sh", &image("traefik")?, "-c", LISTEN])?.1.parse()?;
    let startup = Startup { routes: DIRECTORY, entry_points: &[HTTP], .. };
    let proxy = start_proxy(engine, &network, &["--publish", "127.0.0.1::80"], startup.arguments()).await?;
    let address = docker(&["port", &proxy.host.container.id, "80/tcp"], "")?;
    Ok((proxy, address, [8001, 8002, 8003, 8004, 8005, 8006].map(|port| (backends, port).into())))
}

// --- [REQUESTS]

pub(crate) fn route_to<'route>(host: &'route str, path: &'route str, backend: SocketAddr) -> Route<'route> {
    Route { entry_point: HTTP, host: Some(host), path: Some(path), backends: vec![backend.into()], .. }
}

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
