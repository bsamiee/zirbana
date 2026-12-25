use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use async_trait::async_trait;
use zirbana_docker_tests::{docker, named};
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, Host};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) type Outcome<T = ()> = Result<T, Box<dyn core::error::Error>>;

pub(crate) const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };
pub(crate) const ENTRY_POINT: &str = "web";
pub(crate) const DIRECTORY: &str = "/routes";

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error(transparent)]
    Docker(#[from] io::Error),
    #[error(transparent)]
    Route(#[from] RouteError),
    #[error("{0} is no address")]
    Address(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Container {
    pub name: String,
    pub image: String,
}

impl Container {
    pub(crate) fn start() -> Outcome<Self> {
        let startup = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &[EntryPoint { name: ENTRY_POINT, port: 80, .. }], ping: None, resolver: None };
        Self::started(network()?, startup.arguments(), &["--publish", "127.0.0.1::80"])
    }

    pub(crate) fn started(name: String, arguments: impl Iterator<Item = String>, options: &[&str]) -> Outcome<Self> {
        let mut images: BTreeMap<String, String> = toml::from_str(include_str!("../../../../../crates/infrastructure/placement/images.toml"))?;
        let image = images.remove("traefik").ok_or("the catalog names no Traefik image")?;
        let (start, arguments) = (format!("mkdir -p {DIRECTORY} && exec traefik \"$@\""), arguments.collect::<Vec<_>>());
        let container = ["run", "--detach", "--name", &name, "--network", &name].into_iter().chain(options.iter().copied());
        let command = ["--entrypoint", "sh", &image, "-c", &start, "traefik"].into_iter().chain(arguments.iter().map(String::as_str));
        docker(&container.chain(command).collect::<Vec<_>>(), "")?;
        Ok(Self { name, image })
    }

    pub(crate) fn exec(&self, script: &str, input: &str) -> io::Result<String> { docker(&["exec", "--interactive", &self.name, "sh", "-c", script], input) }
}

pub(crate) fn network() -> io::Result<String> {
    let name = named("zirbana-reverse-proxy")?;
    docker(&["network", "create", &name], "")?;
    Ok(name)
}

#[async_trait]
impl Host for Container {
    type Error = Failure;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Failure> {
        let held = self.exec(&format!("test ! -e {path} || {{ echo held; cat {path}; }}"), "")?;
        Ok(held.strip_prefix("held").map(|text| text.trim_start_matches('\n').as_bytes().to_vec()))
    }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), Failure> {
        let script = if contents.is_some() { format!("cat > /tmp/next && mv /tmp/next {path}") } else { format!("rm -f {path}") };
        Ok(self.exec(&script, &String::from_utf8_lossy(contents.unwrap_or_default())).map(drop)?)
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, Failure> { Ok(self.exec(&format!("wget -qO - '{url}'"), "")?.into_bytes()) }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, Failure> {
        let connections = self.exec("netstat -tn | awk '$6 ~ /^(ESTABLISHED|SYN_SENT)$/ { print $5 }'", "")?;
        connections.lines().map(|peer| peer.trim_start_matches("::ffff:").parse().map_err(|_| Failure::Address(peer.to_owned()))).collect()
    }

    async fn log(&self) -> Result<Vec<u8>, Failure> { Ok(docker(&["logs", &self.name], "")?.into_bytes()) }
}
