use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::{net::TcpStream, sync::Arc};

use async_trait::async_trait;
use nonempty_collections::NEBTreeSet;
use zirbana_docker_tests::{docker, named};
use zirbana_faults::Line;
use zirbana_reverse_proxy::traefik::configuration::Routes;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, Host, Proxy, Route, RouteError};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };
pub(crate) const DIRECTORY: &str = "/routes";
pub(crate) const WITHIN: Duration = Duration::from_secs(30);
const HTTP_ENTRY_POINT: &str = "web";

// --- [HOST]

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error(transparent)]
    Docker(#[from] io::Error),
    #[error(transparent)]
    Route(#[from] RouteError),
}

#[derive(Debug, Clone)]
pub(crate) struct Container {
    pub name: String,
    pub address: String,
    pub line: Option<Arc<Line>>,
}

impl Container {
    pub(crate) async fn exec(&self, script: &str, input: &str) -> Result<String, Failure> {
        let effect = async { docker(&["exec", "--interactive", &self.name, "sh", "-c", script], input).map_err(Failure::from) };
        match &self.line {
            Some(line) => line.call(effect, || io::Error::from(io::ErrorKind::ConnectionReset).into()).await,
            None => effect.await,
        }
    }
}

#[async_trait]
impl Host for Container {
    type Error = Failure;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Failure> {
        Ok(self.exec(&format!("test ! -e {path} || {{ echo present; cat {path}; }}"), "").await?.strip_prefix("present\n").map(|contents| contents.as_bytes().to_vec()))
    }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), Failure> {
        let script = match contents {
            Some(_) => format!("cat > /tmp/next && mv /tmp/next {path}"),
            None => format!("rm -f {path}"),
        };
        self.exec(&script, &String::from_utf8_lossy(contents.unwrap_or_default())).await.map(drop)
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, Failure> { self.exec(&format!("wget -qO - '{url}'"), "").await.map(String::into_bytes) }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, Failure> {
        let connections = self.exec("netstat -tn | awk '$6 ~ /^(ESTABLISHED|SYN_SENT)$/ { print $5 }'", "").await?;
        connections.lines().map(|peer| peer.trim_start_matches("::ffff:").parse::<SocketAddr>().map_err(|error| io::Error::other(format!("{peer}: {error}")).into())).collect()
    }

    async fn log(&self) -> Result<Vec<u8>, Failure> { Ok(docker(&["logs", &self.name], "")?.into_bytes()) }
}

// --- [CONTAINERS]

pub(crate) fn create_network() -> io::Result<String> {
    let name = named(env!("CARGO_PKG_NAME"))?;
    docker(&["network", "create", &name], "")?;
    Ok(name)
}

pub(crate) fn start_container(network: &str, arguments: &[&str]) -> io::Result<(String, String)> {
    let name = named(env!("CARGO_PKG_NAME"))?;
    docker(&[&["run", "--detach", "--name", &name, "--network", network], arguments].concat(), "")?;
    let address = docker(&["inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &name], "")?;
    Ok((name, address))
}

fn traefik_image() -> Result<String, Box<dyn Error>> {
    let mut images: BTreeMap<String, String> = toml::from_str(include_str!("../../../../../crates/infrastructure/placement/images.toml"))?;
    Ok(images.remove("traefik").ok_or("the catalog names no Traefik image")?)
}

pub(crate) async fn start_proxy(network: &str, options: &[&str], arguments: impl Iterator<Item = String>) -> Result<Proxy<Container>, Box<dyn Error>> {
    let (image, start, arguments) = (traefik_image()?, format!("mkdir -p {DIRECTORY} && exec traefik \"$@\""), arguments.collect::<Vec<_>>());
    let command = ["--entrypoint", "sh", &image, "-c", &start, "traefik"].into_iter().chain(arguments.iter().map(String::as_str));
    let (name, address) = start_container(network, &options.iter().copied().chain(command).collect::<Vec<_>>())?;
    let proxy = Proxy { host: Container { name, address, line: None }, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() };
    proxy.answering(WITHIN).await?;
    Ok(proxy)
}

pub(crate) async fn start_proxy_with_backends() -> Result<(Proxy<Container>, String, [SocketAddr; 6]), Box<dyn Error>> {
    const LISTEN: &str = r#"for port in $(seq 8001 8006); do nc -lk -p "$port" -e sh -c "$ANSWER" sh "$(hostname -i):$port" & done; wait"#;
    const ANSWER: &str = r#"ANSWER=read -r method _
        while read -r line && [ ${#line} -gt 1 ]; do :; done
        [ "$method" = GET ] || read -r line
        printf "HTTP/1.1 200 OK\r\ncontent-length: ${#1}\r\nconnection: close\r\n\r\n$1""#;
    let network = create_network()?;
    let backends: IpAddr = start_container(&network, &["--env", ANSWER, "--entrypoint", "sh", &traefik_image()?, "-c", LISTEN])?.1.parse()?;
    let entry_points = [EntryPoint { name: HTTP_ENTRY_POINT, port: 80, read_timeout: Some(Duration::from_secs(3)), .. }];
    let startup = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &entry_points, ping: None, resolver: None };
    let proxy = start_proxy(&network, &["--publish", "127.0.0.1::80"], startup.arguments()).await?;
    let address = docker(&["port", &proxy.host.name, "80/tcp"], "")?;
    Ok((proxy, address, [8001, 8002, 8003, 8004, 8005, 8006].map(|port| (backends, port).into())))
}

// --- [REQUESTS]

pub(crate) fn routes_to<'rule>(routes: impl IntoIterator<Item = (&'rule str, &'rule str, SocketAddr)>) -> Result<Routes, RouteError> {
    let routes = routes.into_iter().map(|(host, path, backend)| (host, path, NEBTreeSet::new(backend))).collect::<Vec<_>>();
    Routes::new(routes.iter().map(|(host, path, backends)| Route { host, path: Some(*path), entry_point: HTTP_ENTRY_POINT, terminates_tls: false, backends, response_timeout: None, health: None }))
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
