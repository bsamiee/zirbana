use core::error::Error;
use core::num::NonZero;
use std::io;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Project as Definition;
use zirbana::reference::LOCAL;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::ownership::checkout;
use zirbana_deployment::plan::Target;
use zirbana_deployment::record::Instance;
use zirbana_deployment::state::ClaimStore;
use zirbana_deployment::{DeploymentError, DriverError, rollout};
use zirbana_docker::{Docker, Label, Project};
use zirbana_placement::catalog::{Generated, instance};
use zirbana_placement::postgres::{POOLER_PORT, PORT};
use zirbana_postgres::Endpoints;
use zirbana_state::Files;
use zirbana_state::environment::ClaimStore;

use super::cleanup::Cleanup;
use super::endpoint::local_docker;
use super::unique;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct LocalServices {
    pub(crate) docker: Docker,
    pub(crate) backend: Name,
    pub(crate) project: Project,
    pub(crate) host: Host,
    cleanup: Cleanup,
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
        let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
        let engine = Engine::read(env!("CARGO_BIN_EXE_zirbana").into())?;
        let host = Host { root, home, path: std::env::var_os("PATH").unwrap_or_default(), engine, auth_config: None, doppler_token: None, started: Timestamp::now() };
        Ok(Self { docker, backend, project, host, cleanup, _folder: folder })
    }

    pub(crate) async fn apply(&self, resources: Value, local: Value) -> Result<(), Box<dyn Error>> {
        let apps = resources.as_object().into_iter().flatten().map(|(app, resources)| json!({"id": format!("app:{app}"), "source": {"node": {"path": format!("./{app}")}}, "resources": resources}));
        let document = json!({"schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "local": local, "apps": apps.collect::<Vec<_>>()});
        self.apply_document(&document).await?;
        Ok(())
    }

    pub(crate) async fn apply_document(&self, document: &Value) -> Result<(), Box<dyn Error>> {
        let document = Definition::from_json(document.to_string().as_bytes()).map_err(|error| io::Error::other(format!("{error:?}")))?.into_document();
        let host = Host { started: Timestamp::now(), ..self.host.clone() };
        let applied = Box::pin(rollout::apply(&mut Run::new("apply", host.started), &document, &Target::Local, NonZero::new(2), &host)).await?;
        applied.failures.into_iter().map(|(_, failure)| failure).next().map_or(Ok(()), |failure: DeploymentError| Err(failure.into()))
    }

    pub(crate) async fn stored(&self, category: ServiceKind) -> io::Result<Instance> {
        let store = ClaimStore::new(Files::new(EngineHome::User(&self.host.home).path(Location::Checkout { project: &self.project.name })), &self.backend, None);
        let store = ClaimStore::File { store, backend: self.backend.clone() };
        let mut state = store.read(&literal!(Name, LOCAL)).await.map_err(io::Error::other)?;
        let name = instance(category);
        state.contents.record.instances.remove(&name).ok_or_else(|| io::Error::other(format!("the store kept no record of {name}")))
    }

    pub(crate) fn container(&self, category: ServiceKind) -> String { self.project.container_name(instance(category)) }

    pub(crate) async fn closed(self) -> io::Result<()> { self.cleanup.closed().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

pub(crate) fn endpoints(held: &Instance) -> io::Result<Endpoints<'_>> {
    Ok(Endpoints { server: recorded_port(held, PORT)?, pooler: Some(recorded_port(held, POOLER_PORT)?), password: secret(held, Generated::Password)?, .. })
}

pub(crate) fn driver(outcome: Result<(), Box<dyn Error>>) -> Option<NEVec<DriverError>> {
    match *outcome.err()?.downcast::<DeploymentError>().ok()? {
        DeploymentError::Driver(errors) => Some(errors),
        _ => None,
    }
}
