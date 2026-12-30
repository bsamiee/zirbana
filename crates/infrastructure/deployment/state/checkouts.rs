use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::task;
use zirbana::literal;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, ProcessReference, RecordedName};
use zirbana_docker::Project;
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::{entries, existing};
use zirbana_service_manager::ServiceId;

use super::work::Rewrite;
use super::{ClaimStore, Snapshot};
use crate::DeploymentError;
use crate::definition::values::Endpoint;
use crate::host::ownership::{checkout_name, network_alias};
use crate::host::paths::{EngineHome, Location};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub folder: OsString,
    pub disk: Option<OsString>,
    pub docker: Option<CheckoutDocker>,
    pub guest: Option<zirbana::local::Docker>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ports: BTreeMap<Address, NonZero<u16>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub container_ports: BTreeMap<Address, NonZero<u16>> = BTreeMap::new(),
    #[serde(default, skip_serializing_if = "Writers::is_empty")]
    pub paused: Writers = Writers { containers: BTreeSet::new(), daemons: BTreeSet::new() },
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub databases: BTreeMap<Address, BranchedDatabase> = BTreeMap::new(),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct BranchedDatabase {
    pub url: String,
    pub environment: RecordedName,
    #[schemars(with = "Option<String>")]
    pub expires: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct CheckoutDocker {
    pub daemon: String,
    pub socket: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema, Rewrite)]
#[serde(deny_unknown_fields)]
pub struct Writers {
    pub containers: BTreeSet<String>,
    pub daemons: BTreeSet<ServiceId>,
}

impl Writers {
    pub(crate) const fn is_empty(&self) -> bool { self.containers.is_empty() && self.daemons.is_empty() }
}

impl Checkout {
    pub(crate) fn without_session(self) -> Self { Self { ports: self.ports.into_iter().chain(self.container_ports.clone()).collect(), ..self } }

    #[expect(clippy::expect_used, reason = "names and a digest form a hostname")]
    pub(crate) fn endpoints(&self, project: &Project, document: &Document) -> BTreeMap<Address, Endpoint> {
        let checkout = checkout_name(project);
        let published = listening(project, document).filter_map(|Listening { workload, name, alias, port }| {
            let published = self.ports.get(&workload)?.get();
            let url = format!("http://{name}.{checkout}.localhost:{published}").parse().expect("the URL of a workload");
            Some((workload, Endpoint { url, host: (Ipv4Addr::LOCALHOST, published).into(), network: format!("{alias}:{port}") }))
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

// --- [LISTENERS]

#[derive(Debug)]
pub(crate) struct Listening {
    pub workload: Address,
    pub name: String,
    pub alias: String,
    pub port: NonZero<u16>,
}

// --- [RECORDS]

#[derive(Default)]
pub(crate) struct Records {
    pub projects: Vec<(String, Checkout)>,
    pub ports: BTreeSet<NonZero<u16>>,
    pub unfinished: Vec<PathBuf>,
}

impl Records {
    pub(crate) async fn read(home: EngineHome<'_>) -> Result<(Self, Vec<DeploymentError>), DeploymentError> {
        let directories = folders(home).await?;
        let (unfinished, folders): (Vec<_>, Vec<_>) = directories.into_iter().partition(|path| path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with('.')));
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

// --- [LISTENERS]

pub(crate) fn listening(project: &Project, document: &Document) -> impl Iterator<Item = Listening> { processes(project, document).chain(containers(project, document)) }

fn processes(project: &Project, document: &Document) -> impl Iterator<Item = Listening> {
    document.apps.iter().flat_map(move |app| {
        app.processes().filter_map(move |(process, declared)| {
            let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
            let (name, alias) = (format!("{process}.{}", app.id.name()), network_alias(project, reference.hostname()));
            Some(Listening { workload: (&reference).into(), name, alias, port: app.serving_port(declared)? })
        })
    })
}

fn containers(project: &Project, document: &Document) -> impl Iterator<Item = Listening> {
    document.local.containers.iter().filter_map(move |container| {
        let name = container.id.name();
        Some(Listening { workload: (&container.id).into(), name: name.to_string(), alias: network_alias(project, name), port: container.port? })
    })
}

// --- [RECORDS]

pub(crate) async fn folders(home: EngineHome<'_>) -> Result<Vec<PathBuf>, DeploymentError> {
    let held = entries(home.path(Location::Checkouts)).await?;
    Ok(held.into_iter().filter(|(_, metadata)| metadata.is_dir()).map(|(records, _)| records).collect())
}

pub(crate) async fn recorded(home: EngineHome<'_>, project: &str) -> Result<Snapshot, DeploymentError> {
    let reading = ClaimStore::checkout(home, project).read(&literal!(Name, LOCAL)).await;
    reading.map_err(|failure| DeploymentError::from(failure).during(format!("read checkout `{project}`")))
}

pub(crate) fn mounted_at(folder: &Path) -> io::Result<Option<OsString>> {
    let device = fs_err::metadata(folder)?.dev();
    let within = folder.ancestors().take_while(|outer| fs_err::metadata(outer).is_ok_and(|held| held.dev() == device));
    Ok(within.last().filter(|top| top.parent().is_some()).map(|top| top.as_os_str().to_owned()))
}

pub(crate) async fn locked(home: EngineHome<'_>, project: &str) -> io::Result<Lock> { LockFile::new(home.path(Location::CheckoutLock { project })).lock_async(Access::Exclusive).await }
