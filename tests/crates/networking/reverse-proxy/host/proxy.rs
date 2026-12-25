use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use async_trait::async_trait;
use nonempty_collections::NEBTreeSet;
use zirbana_docker_tests::{docker, named};
use zirbana_faults::Line;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, Host, Proxy, Routes};
use zirbana_reverse_proxy::{Listener, Route, RouteError};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) type Outcome<T = ()> = Result<T, Box<dyn core::error::Error>>;

pub(crate) const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };
pub(crate) const DIRECTORY: &str = "/routes";
pub(crate) const WITHIN: Duration = Duration::from_secs(30);
const ENTRY_POINT: &str = "web";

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
        let held = self.exec(&format!("test ! -e {path} || {{ echo held; cat {path}; }}"), "").await?;
        Ok(held.strip_prefix("held").map(|text| text.trim_start_matches('\n').as_bytes().to_vec()))
    }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), Failure> {
        let script = if contents.is_some() { format!("cat > /tmp/next && mv /tmp/next {path}") } else { format!("rm -f {path}") };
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

pub(crate) fn network() -> io::Result<String> {
    let name = named("zirbana-reverse-proxy")?;
    docker(&["network", "create", &name], "")?;
    Ok(name)
}

pub(crate) fn beside(network: &str, arguments: &[&str]) -> io::Result<(String, String)> {
    let name = named("zirbana-reverse-proxy")?;
    docker(&[&["run", "--detach", "--name", &name, "--network", network], arguments].concat(), "")?;
    let address = docker(&["inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &name], "")?;
    Ok((name, address))
}

fn image() -> Outcome<String> {
    let mut images: BTreeMap<String, String> = toml::from_str(include_str!("../../../../../crates/infrastructure/placement/images.toml"))?;
    Ok(images.remove("traefik").ok_or("the catalog names no Traefik image")?)
}

pub(crate) async fn started(network: &str, options: &[&str], arguments: impl Iterator<Item = String>) -> Outcome<Proxy<Container>> {
    let (image, start, arguments) = (image()?, format!("mkdir -p {DIRECTORY} && exec traefik \"$@\""), arguments.collect::<Vec<_>>());
    let command = ["--entrypoint", "sh", &image, "-c", &start, "traefik"].into_iter().chain(arguments.iter().map(String::as_str));
    let (name, address) = beside(network, &options.iter().copied().chain(command).collect::<Vec<_>>())?;
    let proxy = Proxy { host: Container { name, address, line: None }, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() };
    proxy.answering(WITHIN).await?;
    Ok(proxy)
}

pub(crate) async fn serving() -> Outcome<(Proxy<Container>, String, [SocketAddr; 6])> {
    const LISTEN: &str = r#"for port in $(seq 8001 8006); do nc -lk -p "$port" -e sh -c "$ANSWER" sh "$(hostname -i):$port" & done; wait"#;
    const ANSWER: &str = r#"ANSWER=read -r method _
        while read -r line && [ ${#line} -gt 1 ]; do :; done
        [ "$method" = GET ] || read -r line
        printf "HTTP/1.1 200 OK\r\ncontent-length: ${#1}\r\nconnection: close\r\n\r\n$1""#;
    let network = network()?;
    let backends: IpAddr = beside(&network, &["--env", ANSWER, "--entrypoint", "sh", &image()?, "-c", LISTEN])?.1.parse()?;
    let entry_points = [EntryPoint { name: ENTRY_POINT, port: 80, read_timeout: Some(Duration::from_secs(3)), .. }];
    let startup = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &entry_points, ping: None, resolver: None };
    let proxy = started(&network, &["--publish", "127.0.0.1::80"], startup.arguments()).await?;
    let address = docker(&["port", &proxy.host.name, "80/tcp"], "")?;
    Ok((proxy, address, [8001, 8002, 8003, 8004, 8005, 8006].map(|port| (backends, port).into())))
}

// --- [REQUESTS]

pub(crate) fn routes<'text>(stated: impl IntoIterator<Item = (&'text str, &'text str, SocketAddr)>) -> Result<Routes, RouteError> {
    let stated = stated.into_iter().map(|(host, path, backend)| (host, path, NEBTreeSet::new(backend))).collect::<Vec<_>>();
    Routes::new(stated.iter().map(|(host, path, backends)| Route { host, path: Some(*path), listener: Listener::Http { entry_point: ENTRY_POINT }, backends, response_timeout: None }))
}

pub(crate) fn asked(proxy: &str, host: &str, path: &str) -> io::Result<Option<SocketAddr>> {
    let mut stream = TcpStream::connect(proxy)?;
    write!(stream, "GET {path} HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n\r\n")?;
    answered(stream)
}

pub(crate) fn answered(mut stream: TcpStream) -> io::Result<Option<SocketAddr>> {
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer.lines().last().and_then(|backend| backend.parse().ok()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_request_reaches_the_route_its_host_and_path_name_and_never_administration() -> Outcome {
    let (proxy, address, [any, archive, shop, cafe, files, braces]) = serving().await?;
    let stated = [
        ("*.example.com", "/", any),
        ("*.example.com", "/orders/archive", archive),
        ("a.example.com", "/", shop),
        ("a.example.com", "/caf%C3%A9", cafe),
        ("a.example.com", "/files/", files),
        ("a.example.com", "/api{{v1}}", braces),
    ];
    proxy.install("shop", &routes(stated)?, WITHIN).await?;
    let requests = [
        ("A.Example.com", "/", Some(shop)),
        ("a.example.com", "/orders/archive", Some(shop)),
        ("b.example.com", "/orders/archive/2026?page=2", Some(archive)),
        ("b.example.com", "/orders/archives", Some(any)),
        ("c.b.example.com", "/", None),
        ("example.com", "/", None),
        ("a.example.com", "/caf%c3%a9/menu", Some(cafe)),
        ("a.example.com", "/files", Some(shop)),
        ("a.example.com", "/files/2026", Some(files)),
        ("a.example.com", "/api{{v1}}/orders", Some(braces)),
    ];
    let reached = requests.iter().map(|&(host, path, _)| Ok((host, path, asked(&address, host, path)?))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(reached, requests);
    let listens = async |port: u16| proxy.host.exec(&format!("nc -z -w 3 {} {port}", proxy.host.address), "").await.is_ok();
    assert_eq!((listens(80).await, listens(ADMINISTRATION.port.get()).await), (true, false), "the network reaches the entry point alone");
    Ok(())
}
