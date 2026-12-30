use core::net::Ipv4Addr;
use std::sync::nonpoison::Mutex;
use std::{collections::BTreeMap, io};

use itertools::Itertools;
use tempfile::TempDir;
use zirbana_docker_tests::{Network, docker};

use crate::container::Container;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [IMPAIRMENTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Symptom {
    Lag,
    Lameness,
    Silence,
}

#[must_use]
#[derive(Debug)]
pub struct Impairment<'server>(&'server NameServer);

impl Impairment<'_> {
    pub fn end(self) -> io::Result<()> { self.0.revise(|state| state.symptom = None) }
}

// --- [NAME_SERVERS]

#[derive(Debug)]
pub struct NameServer {
    pub host: String,
    pub address: Ipv4Addr,
    state: Mutex<State>,
}

impl NameServer {
    pub(crate) fn boot(network: &Network, host: &str) -> io::Result<Self> {
        let directory = TempDir::new_in("/tmp")?;
        fs_err::write(directory.path().join("Corefile"), ". {\n}\n")?;
        let container = Container::start(network, "coredns", directory, &[])?;
        Ok(Self { host: host.to_owned(), address: container.address, state: Mutex::new(State { container, zones: BTreeMap::new(), symptom: None }) })
    }

    pub(crate) fn wait_running(&self) -> io::Result<()> { self.state.lock().container.wait("CoreDNS-") }

    pub fn serve(&self, apex: &str, records: &str) -> io::Result<()> {
        let host = &self.host;
        let zone = format!("$TTL 300\n@ SOA {host}. hostmaster.{host}. 1 3600 600 86400 60\n{records}\n");
        self.revise(|state| state.zones.extend([(apex.to_owned(), zone)]))
    }

    pub fn forget(&self, apex: &str) -> io::Result<()> { self.revise(|state| state.zones.retain(|held, _| held != apex)) }

    pub fn impair(&self, symptom: Symptom) -> io::Result<Impairment<'_>> { self.revise(|state| state.symptom = Some(symptom)).map(|()| Impairment(self)) }

    fn revise(&self, change: impl FnOnce(&mut State)) -> io::Result<()> {
        let mut state = self.state.lock();
        change(&mut state);
        let plugin = match state.symptom {
            None => Some(""),
            Some(Symptom::Lag) => None,
            Some(Symptom::Lameness) => Some("header {\nresponse clear aa\n}"),
            Some(Symptom::Silence) => Some("acl {\ndrop\n}"),
        };
        plugin.map_or(Ok(()), |plugin| state.load(plugin))
    }
}

#[derive(Debug)]
struct State {
    container: Container,
    zones: BTreeMap<String, String>,
    symptom: Option<Symptom>,
}

impl State {
    fn load(&mut self, plugin: &str) -> io::Result<()> {
        let directory = self.container.directory.path();
        let blocks = self.zones.keys().format_with("", |apex, block| block(&format_args!("{apex} {{\n{plugin}\nfile {apex}\n}}\n")));
        fs_err::write(directory.join("Corefile"), format!(". {{\n{plugin}\n}}\n{blocks}"))?;
        self.zones.iter().try_for_each(|(apex, zone)| fs_err::write(directory.join(apex), zone))?;
        docker(&["kill", "--signal=USR1", &self.container.name], "")?;
        self.container.wait("Reloading complete")
    }
}
