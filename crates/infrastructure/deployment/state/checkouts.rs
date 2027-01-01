use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use tokio::task;
use url::{Host, Url};
use zirbana::app::App;
use zirbana::literal;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL};
use zirbana_docker::Project;
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::{entries, existing};
use zirbana_reachability::paths;
use zirbana_service_manager::ServiceId;

use super::work::{Infrastructure, stored};
use super::{ClaimStore, Snapshot};
use crate::host::ownership::{checkout_name, network_alias};
use crate::host::paths::{EngineHome, Location};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[stored(Default, schemars::JsonSchema)]
pub struct Checkout {
    pub folder: OsString,
    pub disk: Option<OsString>,
    pub docker: Option<CheckoutDocker>,
    pub guest: Option<zirbana::local::Docker>,
    pub ports: BTreeMap<Address, NonZero<u16>> = BTreeMap::new(),
    pub container_ports: BTreeMap<Address, NonZero<u16>> = BTreeMap::new(),
    pub paused: Writers = Writers { containers: BTreeSet::new(), daemons: BTreeSet::new() },
    pub databases: BTreeMap<Address, String> = BTreeMap::new(),
}

impl Checkout {
    pub(crate) fn without_session(self) -> Self { Self { ports: self.ports.into_iter().chain(self.container_ports.clone()).collect(), ..self } }

    pub(crate) fn endpoints(&self, project: &Project, document: &Document) -> BTreeMap<Address, PublishedWorkload> {
        let checkout = checkout_name(project);
        let published = listening(project, document).filter_map(|(workload, name, network)| {
            let port = Some(*self.ports.get(&workload)?);
            let [public, local] = [Host::Domain(format!("{name}.{checkout}.localhost")), Host::Ipv4(Ipv4Addr::LOCALHOST)].map(|host| paths::Endpoint { host: Some(host), port, .. });
            Some((workload, PublishedWorkload { public, local, network }))
        });
        published.collect()
    }

    pub(crate) async fn is_gone(&self) -> io::Result<bool> {
        let (folder, disk) = (self.folder.clone(), self.disk.clone());
        let judging = task::spawn_blocking(move || {
            let is_absent = existing(fs_err::metadata(folder))?.is_none();
            let is_mounted = |recorded: OsString| existing(mounted_at(recorded.as_ref())).map(|found| found.flatten() == Some(recorded));
            Ok::<_, io::Error>(is_absent && disk.map_or(Ok(true), is_mounted)?)
        });
        judging.await?
    }
}

#[stored(schemars::JsonSchema)]
pub struct CheckoutDocker {
    pub daemon: String,
    pub socket: PathBuf,
}

#[stored(Default, schemars::JsonSchema)]
pub struct Writers {
    pub containers: BTreeSet<String>,
    pub daemons: BTreeSet<ServiceId>,
}

impl Writers {
    pub(crate) const fn is_empty(&self) -> bool { self.containers.is_empty() && self.daemons.is_empty() }
}

pub(crate) struct PublishedWorkload {
    pub public: paths::Endpoint,
    pub local: paths::Endpoint,
    pub network: paths::Endpoint,
}

impl PublishedWorkload {
    pub(crate) fn url(&self) -> Option<Url> {
        let (host, port) = self.public.socket()?;
        format!("http://{host}:{port}").parse().ok()
    }
}

#[derive(Default)]
pub(crate) struct Records {
    pub projects: Vec<(String, Checkout)>,
    pub ports: BTreeSet<NonZero<u16>>,
    pub unfinished: Vec<PathBuf>,
}

impl Records {
    pub(crate) async fn read(home: EngineHome<'_>) -> Result<(Self, Vec<DeploymentError>), DeploymentError> {
        let directories = entries(home.path(Location::Checkouts)).await?.into_iter().filter(|(_, metadata)| metadata.is_dir()).map(|(records, _)| records);
        let (unfinished, folders): (Vec<_>, Vec<_>) = directories.partition(|path| path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with('.')));
        let names = folders.iter().filter_map(|path| path.file_name()?.to_str());
        let reading = names.map(async |project| Ok::<_, DeploymentError>((project.to_owned(), recorded(home, project).await?)));
        let (states, unread): (Vec<_>, _) = join_all(reading).await.into_iter().partition_result();
        let workloads = states.iter().flat_map(|(_, state)| &state.checkout).flat_map(|checkout| checkout.ports.values().chain(checkout.container_ports.values()).copied());
        let ports = workloads.chain(states.iter().flat_map(|(_, state)| state.services.ports(None).into_values())).collect();
        let projects = states.into_iter().filter_map(|(project, state)| Some((project, state.checkout?))).collect();
        Ok((Self { projects, ports, unfinished }, unread))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: OsString }

pub(crate) fn listening(project: &Project, document: &Document) -> impl Iterator<Item = (Address, String, paths::Endpoint)> {
    let processes = document.apps.iter().flat_map(App::processes).filter_map(move |process| {
        let network = paths::Endpoint { host: Some(Host::Domain(network_alias(project, process.reference().hostname()))), port: Some(process.serving_port()?), .. };
        Some((process.address(), format!("{}.{}", process.name, process.app.id.name()), network))
    });
    let containers = document.local.environment.containers.iter().filter_map(move |container| {
        let name = container.id.name();
        let network = paths::Endpoint { host: Some(Host::Domain(network_alias(project, name))), port: Some(container.port?), .. };
        Some(((&container.id).into(), name.to_string(), network))
    });
    processes.chain(containers)
}

pub(crate) async fn recorded(home: EngineHome<'_>, project: &str) -> Result<Snapshot, DeploymentError> {
    let reading = ClaimStore::checkout(home, project).read(&literal!(Name, LOCAL)).await;
    reading.map_err(during(format_args!("read checkout `{project}`")))
}

pub(crate) fn mounted_at(folder: &Path) -> io::Result<Option<OsString>> {
    let device = fs_err::metadata(folder)?.dev();
    let within = folder.ancestors().take_while(|outer| fs_err::metadata(outer).is_ok_and(|held| held.dev() == device));
    Ok(within.last().filter(|top| top.parent().is_some()).map(|top| top.as_os_str().to_owned()))
}

pub(crate) async fn locked(home: EngineHome<'_>, project: &str) -> io::Result<Lock> { LockFile::new(home.path(Location::CheckoutLock { project })).lock_async(Access::Exclusive).await }
