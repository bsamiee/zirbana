use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use jiff::Timestamp;
use secrecy::SecretString;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{self, Document};
use zirbana::reference::LOCAL;
use zirbana_deployment::definition::Source;
use zirbana_deployment::definition::target::Target;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::state::record::Instance;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_deployment::{DeploymentError, releases, releases::Applied};
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::{Generated, instance};
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_postgres::{Connection, Hosting, Server};
use zirbana_state::Files;

use super::endpoint::local_docker;
use super::{ENGINE, own_project, unique};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct LocalServices {
    pub(crate) docker: Docker,
    pub(crate) backend: Name,
    pub(crate) project: Project,
    pub(crate) host: Host,
    _folder: TempDir,
}

impl LocalServices {
    pub(crate) async fn new(case: &str) -> io::Result<Self> {
        let (docker, folder) = (local_docker().await?, tempfile::tempdir()?);
        let backend = Name::try_new(unique(case)).map_err(io::Error::other)?;
        let [root, home] = ["project", "home"].map(|name| folder.path().join(name));
        [&root, &home].into_iter().try_for_each(fs_err::create_dir)?;
        let root = fs_err::canonicalize(root)?;
        let project = checkout(&backend, &root);
        own_project(&docker, &project.name)?;
        let engine = Engine::read(ENGINE.into())?;
        let host = Host { root, definition: Source::Project, secret_root: None, sql: None, home, path: std::env::var_os("PATH").unwrap_or_default(), engine, started: Timestamp::now() };
        Ok(Self { docker, backend, project, host, _folder: folder })
    }

    pub(crate) async fn apply(&self, resources: Value, local: Value) -> Result<(), Box<dyn Error>> { self.apply_document(&self.document(&resources, &local)).await }

    pub(crate) fn document(&self, resources: &Value, local: &Value) -> Value {
        let apps = resources.as_object().into_iter().flatten().map(|(app, resources)| json!({"id": format!("app:{app}"), "source": {"node": {"path": format!("./{app}")}}, "resources": resources}));
        json!({"schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "local": local, "apps": apps.collect::<Vec<_>>()})
    }

    pub(crate) async fn applied(&self, document: &Value) -> Result<Applied, Box<dyn Error>> {
        let document = decoded(document)?;
        let host = Host { started: Timestamp::now(), ..self.host.clone() };
        Ok(Box::pin(releases::apply(&Run::new("apply", host.started).with_parallel(NonZero::new(2)), &document, (&Target::Local, &BTreeSet::new()), &host)).await?)
    }

    pub(crate) async fn apply_document(&self, document: &Value) -> Result<(), Box<dyn Error>> {
        self.applied(document).await?.outcome.failures.into_iter().next().map_or(Ok(()), |failure: DeploymentError| Err(failure.into()))
    }

    pub(crate) async fn stored(&self, category: ServiceKind) -> io::Result<Instance> {
        let name = instance(category);
        self.recorded().await?.remove(&name).ok_or_else(|| io::Error::other(format!("the store kept no record of {name}")))
    }

    pub(crate) async fn recorded(&self) -> io::Result<BTreeMap<Name, Instance>> { Ok(self.state().await?.services.instances) }

    pub(crate) async fn state(&self) -> io::Result<Snapshot> {
        let store = ClaimStore::new(Files::new(EngineHome::User(&self.host.home).path(Location::Checkout { project: &self.project.name })), &self.backend, None);
        store.read(&literal!(Name, LOCAL)).await.map_err(io::Error::other)
    }

    pub(crate) fn container(&self, category: ServiceKind) -> String { self.project.container_name(instance(category)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn decoded(document: &Value) -> io::Result<Document> {
    Ok(project::Project::from_json(document.to_string().as_bytes()).map_err(|error| io::Error::other(format!("{error:?}")))?.into_document())
}

pub(crate) fn shared(service: ResourceKind, self_hosted: &[SelfHostedService]) -> Value {
    json!({"selfHosted": self_hosted, "instances": [{"service": service, "id": format!("instance:{}", instance(service.into()))}]})
}

pub(crate) fn recorded_port(held: &Instance, port: NonZero<u16>) -> io::Result<NonZero<u16>> {
    held.ports.get(&port).copied().ok_or_else(|| io::Error::other(format!("no loopback port recorded for {port}")))
}

pub(crate) fn secret(held: &Instance, word: Generated) -> io::Result<&SecretString> { held.secrets.get(&word).ok_or_else(|| io::Error::other(format!("no {word} recorded"))) }

pub(crate) fn credential<'record>(held: &'record Instance, share: &str, word: Generated) -> io::Result<&'record SecretString> {
    held.share_secret(share, word).ok_or_else(|| io::Error::other(format!("no {word} recorded for {share}")))
}

pub(crate) fn postgres(held: &Instance) -> io::Result<Server<'_>> {
    let administrator = Connection { port: recorded_port(held, PORT)?, password: secret(held, Generated::Password)?, .. };
    let hosting = Hosting::SelfHosted { pooler: Some(recorded_port(held, POOLER_PORT)?), former_administrator: None, container: None };
    Ok(Server { administrator, hosting, owner: "tests", concurrency: const { NonZero::new(4).unwrap() }, .. })
}

pub(crate) fn deployment_failure(outcome: Result<(), Box<dyn Error>>) -> Option<DeploymentError> { outcome.err()?.downcast::<DeploymentError>().ok().map(|failure| *failure) }
