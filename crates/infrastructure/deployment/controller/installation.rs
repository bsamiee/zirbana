use core::slice;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_docker::Project;
use zirbana_filesystem::existing;
use zirbana_machine::Machine;
use zirbana_machine::files::{Content, Node};
use zirbana_service_manager::supervision::{Restart, Scope, Stop};
use zirbana_service_manager::{Control, Readiness, Service, ServiceId, ServiceManager, Trigger};
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::host::engine::{CHECKSUMS, Release};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Run, ownership};
use crate::machines::daemons::service_name;
use crate::state::controllers::{Bundle, Settings, Trial};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIGURATION: &str = "document.json";
const REVISIONS: &str = "revisions";
const TRIAL: &str = "trial.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Configuration {
    pub(super) environment: Name,
    pub(super) member: Uuid,
    pub(super) bundle: Bundle,
    pub(super) settings: Settings,
}

pub(super) struct Installation {
    pub(super) root: PathBuf,
    pub(super) lock: PathBuf,
    pub(super) name: String,
}

impl Installation {
    pub(super) fn new(document: &Document, environment: &Name) -> Self {
        let project = ownership::project(&document.backend, environment);
        let root = EngineHome::System.path(Location::Directory(Directory::Controllers)).join(&project.name);
        let lock = root.with_added_extension("lock");
        Self { root, lock, name: service_id(&project).name }
    }

    fn current(&self) -> PathBuf { self.root.join("current") }

    pub(super) fn document(&self) -> PathBuf { self.current().join(CONFIGURATION) }

    fn service(&self, asset: &str, Settings { credentials, limits, .. }: &Settings, lease: Duration) -> Service {
        Service {
            id: ServiceId::new(self.name.clone(), Scope::System),
            program: self.current().join(asset).display().to_string(),
            arguments: vec!["internal".to_owned(), "controller".to_owned(), self.document().display().to_string()],
            environment_file: credentials.clone(),
            working_directory: Some(self.root.clone()),
            limits: *limits,
            trigger: Trigger::Continuous { restart: Restart::OnFailure, readiness: Some(Readiness::Notify { within: lease }), .. },
            stop: Stop { signal: None, within: lease },
            ..
        }
    }

    pub(super) async fn start(
        &self,
        run: &Run,
        services: &ServiceManager,
        (configuration, asset, lease): (&Configuration, &str, Duration),
        engines: &BTreeMap<String, Release>,
        enroll: impl AsyncFnOnce() -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let node = &services.machine;
        let place = async |file: &str, path: &Path| {
            let release = engines.get(file).ok_or_else(|| StateFailure::conflict(&self.root.display(), format_args!("has no engine asset `{file}`")))?;
            release.place(&node.root(), path).await.map_err(DeploymentError::from)
        };
        let starting = async {
            let revision = self.stage(node, configuration, place).await?;
            let former = self.revision(node).await?.filter(|former| *former != revision);
            enroll().await?;
            self.activate(node, &revision).await?;
            let service = self.service(asset, &configuration.settings, lease);
            let restart = async || Ok::<_, DeploymentError>(services.control(&service.id, Control::Restart).await?);
            let changing = async {
                services.reconcile(&self.name, slice::from_ref(&service), |_| true, run.parallel).await?;
                OptionFuture::from(former.as_ref().map(|_| restart())).await.transpose().map(drop)
            };
            let started = changing.await;
            let returning = former.as_ref().filter(|_| started.is_err()).map(async |former| {
                self.activate(node, former).await?;
                restart().await.map_err(|error| error.during("start the former controller"))
            });
            DeploymentError::cleaned(started, OptionFuture::from(returning).await.transpose().map(drop))
        };
        node.root().while_locked(&self.lock, starting, DeploymentError::from).await
    }

    // --- [REVISIONS]

    async fn revision(&self, machine: &Machine) -> Result<Option<PathBuf>, DeploymentError> {
        let current = self.current();
        let nodes = machine.root().observe::<()>([current.as_path()]).await?;
        Ok(nodes.get(&current).and_then(|node| if let Node::Link { target, .. } = node { Some(target.clone()) } else { None }))
    }

    pub(super) async fn stage(&self, machine: &Machine, configuration: &Configuration, place: impl AsyncFn(&str, &Path) -> Result<(), DeploymentError>) -> Result<PathBuf, DeploymentError> {
        let revision = Path::new(REVISIONS).join(Fingerprint::of(configuration)?.to_string());
        let folder = self.root.join(&revision);
        let checksums = configuration.bundle.engines.iter().map(|(asset, artifact)| format!("{}  {asset}\n", hex::encode(artifact.sha256))).join("");
        let engines = configuration.bundle.engines.iter().map(|(asset, engine)| {
            let installed = EngineHome::System.path(Location::Engine { version: &engine.version });
            (asset, engine, [folder.join(asset), self.current().join(asset), installed])
        });
        let engines = engines.collect::<Vec<_>>();
        let digests = machine.root().contents::<[u8; 32]>(engines.iter().flat_map(|(.., files)| files).map(PathBuf::as_path)).await?;
        for (asset, engine, files @ [staged, ..]) in &engines {
            match files.iter().find(|file| digests.get(*file) == Some(&engine.sha256)) {
                Some(present) if present == staged => (),
                Some(source) if machine.root().place([(staged.as_path(), Content::Copy(source.clone()))]).await?.contains(staged) => (),
                Some(_) | None => place(asset, staged).await?,
            }
        }
        let checksums = (folder.join(CHECKSUMS), Content::file(checksums, 0o644));
        let configuration = (folder.join(CONFIGURATION), Content::file(serde_json::to_vec(configuration)?, 0o600));
        machine.root().place([checksums, configuration]).await?;
        Ok(revision)
    }

    pub(super) async fn activate(&self, machine: &Machine, revision: &Path) -> Result<(), DeploymentError> {
        Ok(machine.root().place([(self.current(), Content::Link(revision.into())), (self.root.join(TRIAL), Content::Absent)]).await.map(drop)?)
    }

    pub(super) async fn prune(&self) -> Result<(), DeploymentError> {
        let current = self.root.join(fs_err::tokio::read_link(self.current()).await?);
        let mut revisions = fs_err::tokio::read_dir(self.root.join(REVISIONS)).await?;
        while let Some(revision) = revisions.next_entry().await? {
            match revision.path() {
                path if path == current => (),
                superseded => fs_err::tokio::remove_dir_all(superseded).await?,
            }
        }
        Ok(())
    }

    // --- [TRIALS]

    pub(super) async fn trial(&self) -> io::Result<Option<Trial>> {
        let recorded = existing(fs_err::tokio::read(self.root.join(TRIAL)).await)?;
        Ok(recorded.and_then(|contents| zirbana::decoding::read(&contents).ok()))
    }

    pub(super) async fn record_trial(&self, trial: Option<&Trial>) -> Result<(), DeploymentError> {
        let recorded = trial.map(serde_json::to_vec).transpose()?.map_or(Content::Absent, |contents| Content::file(contents, 0o600));
        Ok(Machine::LOCAL.root().place([(self.root.join(TRIAL), recorded)]).await.map(drop)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn service_id(project: &Project) -> ServiceId { ServiceId::new(service_name(&format!("controller-{project}")), Scope::System) }
