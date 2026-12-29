use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana::secrets::{Resolved, Source};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Content;
use zirbana_service_manager::supervision::{Limits, Restart, Scope, Stop};
use zirbana_service_manager::{Service, ServiceId};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Claim, StateFailure};

use super::{Artifact, Bundle, Enrollment, Fleet, Install, Member, Status, Update, require_shared_state};
use crate::DeploymentError;
use crate::accounts::suppliers::unsupported_by;
use crate::definition::Definition;
use crate::host::engine::{CHECKSUMS, Platform, Release};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run, ownership};
use crate::machines::bootstrap::Destination;
use crate::machines::daemons::{manager, service_name};
use crate::observation::monitoring::{Membership, require_controller};
use crate::operator::Operator;
use crate::state::environment_address;

// --- [VALUES] --------------------------------------------------------------------------

const CONFIGURATION: &str = "document.json";
const EXECUTABLE: &str = "engine";
const REVISIONS: &str = "revisions";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Configuration {
    pub(super) environment: Name,
    pub(super) machine: Name,
    pub(super) member: Uuid,
    pub(super) bundle: Bundle,
    pub(super) workspace: Option<PathBuf>,
    pub(super) credentials: Option<PathBuf>,
}

pub(super) struct Installation {
    pub(super) root: PathBuf,
    pub(super) lock: PathBuf,
    name: String,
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

    fn service(&self, revision: &Path, credentials: Option<PathBuf>, limits: Limits, stop_within: Duration) -> Service {
        Service {
            id: ServiceId::new(self.name.clone(), Scope::System),
            program: self.current().join(EXECUTABLE).display().to_string(),
            arguments: vec!["internal".to_owned(), "controller".to_owned(), self.document().display().to_string()],
            environment: [("ZIRBANA_CONTROLLER_REVISION".to_owned(), revision.display().to_string())].into(),
            environment_file: credentials,
            working_directory: Some(self.root.clone()),
            limits,
            restart: Restart::OnFailure,
            stop: Stop { signal: None, within: stop_within },
            ..
        }
    }

    pub(super) async fn stage(&self, machine: &Machine, configuration: &Configuration, own: &str, place: impl AsyncFn(&str, &Path) -> Result<(), DeploymentError>) -> Result<PathBuf, DeploymentError> {
        let revision = Path::new(REVISIONS).join(Fingerprint::of(configuration)?.to_string());
        let folder = self.root.join(&revision);
        let checksums = configuration.bundle.engines.iter().map(|(asset, artifact)| format!("{}  {asset}\n", hex::encode(artifact.sha256))).join("");
        let engines = configuration.bundle.engines.iter().map(|(asset, engine)| {
            let file = if asset == own { EXECUTABLE } else { asset };
            let installed = EngineHome::System.path(Location::Engine { version: &engine.version });
            (asset, engine, [folder.join(file), self.current().join(file), installed])
        });
        let engines = engines.collect::<Vec<_>>();
        let digests = machine.digests(engines.iter().flat_map(|(.., files)| files).map(PathBuf::as_path), Privilege::Root).await?;
        for (asset, engine, files @ [staged, ..]) in &engines {
            match files.iter().find(|file| digests.get(*file) == Some(&engine.sha256)) {
                Some(present) if present == staged => (),
                Some(source) if machine.place([(staged.as_path(), Content::Copy(source.clone()))], Privilege::Root).await?.contains(staged) => (),
                Some(_) | None => place(asset, staged).await?,
            }
        }
        let checksums = (folder.join(CHECKSUMS), Content::file(checksums, 0o644));
        let configuration = (folder.join(CONFIGURATION), Content::file(serde_json::to_vec(configuration)?, 0o600));
        machine.place([checksums, configuration], Privilege::Root).await?;
        Ok(revision)
    }

    pub(super) async fn activate(&self, machine: &Machine, revision: &Path) -> Result<(), DeploymentError> {
        Ok(machine.place([(self.current(), Content::Link(revision.into()))], Privilege::Root).await.map(drop)?)
    }

    pub(super) async fn prune(&self) -> Result<(), DeploymentError> {
        let machine = Machine::Local;
        let cleaning = async {
            let current = self.root.join(fs_err::tokio::read_link(self.current()).await?);
            let mut revisions = fs_err::tokio::read_dir(self.root.join(REVISIONS)).await?;
            while let Some(revision) = revisions.next_entry().await? {
                match revision.path() {
                    path if path == current => (),
                    superseded => fs_err::tokio::remove_dir_all(superseded).await?,
                }
            }
            Ok(())
        };
        machine.while_locked(&self.lock, Privilege::Root, cleaning, DeploymentError::from).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn service_id(project: &Project) -> ServiceId { ServiceId::new(service_name(&format!("controller-{project}")), Scope::System) }

async fn destination(operator: &Operator<'_>, machine: &Name) -> Result<(Machine, Destination), DeploymentError> {
    let named = operator.environment.ok_or_else(|| unsupported_by(machine, "controller installation needs a named environment"))?;
    let target = named.machines.iter().find(|declared| declared.id.name() == machine).ok_or_else(|| unsupported_by(machine, format!("{} declares no machine with this name", named.id)))?;
    let connection = operator.connections(named).client(target, &operator.state().await?).await?;
    let reached = Machine::from(connection);
    let platform = Destination::read(&reached, machine).await?;
    Ok((reached, platform))
}

fn absolute(path: PathBuf) -> Result<PathBuf, DeploymentError> {
    let is_absolute = path.is_absolute() && path.to_str().is_some();
    is_absolute.ok_or_else(|| DeploymentError::Destination { name: path.display().to_string(), reason: "state an absolute UTF-8 path on the controller machine".to_owned() })?;
    Ok(path)
}

fn require_workspace(document: &Document, environment: &Name, missing: Option<&Name>) -> Result<(), DeploymentError> {
    let Resolved { application, suppliers, state, exchange } = document.secret_sources(Some(crate::definition::target::environment(document, environment)?));
    let sealed = [application, suppliers, state, exchange].into_iter().find_map(|source| match source {
        Source::Sealed { file, .. } => Some(file),
        _ => None,
    });
    missing.zip(sealed).map_or(Ok(()), |(machine, file)| Err(unsupported_by(machine, format!("install with a controller workspace holding the sealed file `{}`", file.display()))))
}

impl From<&Release> for Artifact {
    fn from(release: &Release) -> Self { Self { version: release.version.clone(), sha256: release.sha256 } }
}

// --- [ENROLLMENT]

pub async fn install(run: &Run, definition: &Definition, host: &Host, request: Install) -> Result<Status, DeploymentError> {
    let Install { environment, machine, credentials, workspace, memory, cpus, files } = request;
    let scope = zirbana_state::Scope::default().reading([Address::from(&machine), environment_address()]);
    let limits = Limits { memory: memory.map(|size| size.0), cpus, files };
    let machine = machine.name();
    let credentials = credentials.map(absolute).transpose()?;
    let workspace = workspace.map(absolute).transpose()?;
    let document = definition.document();
    require_shared_state(document, &environment)?;
    let named = crate::definition::target::environment(document, &environment)?;
    let has_workspace = workspace.is_some();
    require_workspace(document, &environment, (!has_workspace).then_some(machine))?;
    let operator = Operator::connecting(run, document, Some(named), host);
    operator
        .claimed(run, scope, "install controller", async |claim| {
            let installation = Installation::new(document, &environment);
            let (reached, platform) = run.bounded(async || destination(&operator, machine).await).await?;
            let services = manager(reached, &platform.home);
            let node = &services.machine;
            let Platform { asset, .. } = Platform::linux(machine, &platform.architecture)?;
            let engines = run.bounded(async || host.engine.releases(node, machine, |file| asset == file).await).await?;
            let bundle = Bundle { document: definition.value()?, engines: engines.iter().map(|(file, release)| (file.clone(), Artifact::from(release))).collect() };
            let fleet = Fleet::new(operator.store().await?.environment(&environment)).await?;
            let location = fleet.location.ok_or_else(|| StateFailure::conflict(&fleet.main, "lost its state during controller installation"))?;
            let enrolling = async |roster: &Claim<String, Enrollment>, enrollment: Enrollment| {
                let installing = async {
                    let prior = node.read(&installation.document(), Privilege::Root).await?.and_then(|prior| zirbana::decoding::read::<Configuration>(&prior).ok());
                    let is_installed = |member: &&Member| {
                        let installed = prior.as_ref().map(|configuration| (&configuration.environment, &configuration.machine, configuration.member));
                        member.asset == asset && installed == Some((&environment, machine, member.id))
                    };
                    let id = fleet.member(&enrollment, machine).filter(is_installed).map_or_else(Uuid::new_v4, |member| member.id);
                    let configuration = Configuration { environment: environment.clone(), machine: machine.clone(), member: id, bundle, workspace, credentials: credentials.clone() };
                    let place = async |file: &str, path: &Path| {
                        let release = engines.get(file).ok_or_else(|| StateFailure::conflict(&installation.root.display(), format_args!("has no engine asset `{file}`")))?;
                        release.place(node, path, Privilege::Root).await.map_err(DeploymentError::from)
                    };
                    let revision = installation.stage(node, &configuration, asset, place).await?;
                    claim.admit().await?;
                    roster.require_current().await?;
                    installation.activate(node, &revision).await?;
                    let mut enrollment = match fleet.session(&enrollment) {
                        Some(_) => enrollment,
                        None => {
                            let session = enrollment.pending.unwrap_or_else(Uuid::new_v4);
                            let opening = Enrollment { pending: Some(session), desired: None, ..enrollment };
                            roster.set(String::new(), Some(opening.clone())).await?;
                            let required = require_controller(&operator, &claim.state(), Membership::Set(Some(session)), fleet.main.lease, claim.require_current(), roster).await;
                            required.map_err(|error| error.during("require the first controller heartbeat"))?;
                            Enrollment { id: session, pending: None, ..opening }
                        }
                    };
                    enrollment.machines.insert(machine.clone(), Member { id, location, asset: asset.to_owned(), workspace: has_workspace });
                    roster.set(String::new(), Some(enrollment)).await?;
                    let service = installation.service(&revision, credentials, limits, fleet.main.lease);
                    let started = services.reconcile(&installation.name, &[service], run.parallel).await;
                    started.map_err(|error| DeploymentError::from(error).during(format!("start the enrolled controller on {machine}. Repeat controller install to resume")))
                };
                run.bounded(async || node.while_locked(&installation.lock, Privilege::Root, installing, DeploymentError::from).await).await
            };
            fleet.change(run, host, enrolling).await?;
            fleet.status(run, &environment).await
        })
        .await
}

pub async fn status(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Status, DeploymentError> {
    run.bounded(async || Fleet::open(run, document, environment, host).await?.status(run, environment).await).await
}

// --- [UPDATES]

pub async fn update(run: &Run, definition: &Definition, environment: &Name, host: &Host) -> Result<Status, DeploymentError> {
    let fleet = Fleet::open(run, definition.document(), environment, host).await?;
    let requesting = async |roster: &Claim<String, Enrollment>, enrollment: Enrollment| {
        let assets = fleet.members(&enrollment).map(|(_, member)| member.asset.as_str()).collect::<BTreeSet<_>>();
        (!assets.is_empty()).ok_or_else(|| unsupported_by(environment, "install a controller before requesting an engine update"))?;
        let missing = fleet.members(&enrollment).find(|(_, member)| !member.workspace).map(|(machine, _)| machine);
        require_workspace(definition.document(), environment, missing)?;
        let releases = run.bounded(async || host.engine.releases(&Machine::Local, environment, |asset| assets.contains(asset)).await).await?;
        let saving = stream::iter(releases).then(async |(asset, release)| {
            let earlier = enrollment.desired.as_ref().and_then(|update| Some((update.bundle.engines.get(&asset)?, update.blobs.get(&asset)?)));
            let blob = match earlier.filter(|(engine, _)| engine.sha256 == release.sha256) {
                Some((_, blob)) => blob.clone(),
                None => roster.save(release.read().await?).await?,
            };
            Ok::<_, DeploymentError>(((asset.clone(), Artifact::from(&release)), (asset, blob)))
        });
        let (engines, blobs) = run.bounded(async || saving.try_collect::<Vec<_>>().await).await?.into_iter().unzip();
        let update = Update { bundle: Bundle { document: definition.value()?, engines }, blobs };
        Ok(roster.set(String::new(), Some(Enrollment { desired: Some(update), ..enrollment })).await?)
    };
    fleet.change(run, host, requesting).await?;
    fleet.status(run, environment).await
}

// --- [WITHDRAWAL]

pub async fn remove(run: &Run, document: &Document, environment: &Name, machine: &Name, host: &Host) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
    require_shared_state(document, environment)?;
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let installation = Installation::new(document, environment);
    let scope = zirbana_state::Scope::default().reading([environment_address()]);
    let (fleet, unfinished) = operator
        .claimed(run, scope, "remove controller", async |claim| {
            let fleet = Fleet::new(operator.store().await?.environment(environment)).await?;
            let withdrawing = async |roster: &Claim<String, Enrollment>, mut enrollment: Enrollment| {
                if roster.found().is_empty() {
                    return Ok(());
                }
                enrollment.machines.remove(machine);
                let session = fleet.session(&enrollment);
                let remaining = Enrollment { desired: session.and(enrollment.desired), ..enrollment };
                claim.admit().await?;
                roster.set(String::new(), Some(remaining.clone())).await?;
                match session {
                    Some(_) => Ok(()),
                    None => {
                        let withdrawal = Membership::Withdraw { id: remaining.id, pending: remaining.pending };
                        let withdrawn = run.bounded(async || require_controller(&operator, &claim.state(), withdrawal, fleet.main.lease, claim.require_current(), roster).await).await;
                        withdrawn.map_err(|error| error.during("withdraw the last controller heartbeat"))?;
                        Ok(roster.set(String::new(), Some(remaining).filter(|left| !left.machines.is_empty())).await?)
                    }
                }
            };
            let Err(error) = fleet.change(run, host, withdrawing).await else { return Ok((fleet, None)) };
            match fleet.read().await {
                Err(unread) => Err(error.cleanup(unread)),
                Ok(enrollment) if enrollment.machines.contains_key(machine) => Err(error),
                Ok(_) => Ok((fleet, Some(error))),
            }
        })
        .await?;
    let uninstalled = run
        .bounded(async || {
            let (reached, platform) = destination(&operator, machine).await?;
            let services = manager(reached, &platform.home);
            let uninstalling = async {
                let is_reinstalled = fleet.read().await?.machines.contains_key(machine);
                (!is_reinstalled).ok_or_else(|| unsupported_by(machine, "a new controller installation replaced the removed one"))?;
                services.reconcile(&installation.name, &[], run.parallel).await?;
                Ok(services.machine.place([(installation.root.as_path(), Content::Absent)], Privilege::Root).await.map(drop)?)
            };
            services.machine.while_locked(&installation.lock, Privilege::Root, uninstalling, DeploymentError::from).await
        })
        .await;
    let failure = DeploymentError::all(unfinished.into_iter().chain(uninstalled.err())).err();
    match (fleet.status(run, environment).await, failure) {
        (Ok(status), failure) => Ok((status, failure)),
        (Err(unread), Some(error)) => Err(error.cleanup(unread)),
        (Err(unread), None) => Err(unread),
    }
}
