use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Document, Version};
use zirbana::reference::Address;
use zirbana::secrets::Source;
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_service_manager::plan::Action;
use zirbana_service_manager::supervision::{Limits, Restart, Scope, Start, Stop};
use zirbana_service_manager::{Control, Service, ServiceId, ServiceManager};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Claim, Environment, StateFailure, store::write_confirmed};

use super::{Artifact, Enrollment, Fleet, Install, Member, PUBLICATION, Status, Update, shared};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run};
use crate::machines::bootstrap::{self, Release};
use crate::machines::daemons::{manager, service_name};
use crate::monitoring::{Membership, require_controller};
use crate::operator::Operator;
use crate::{Definition, DeploymentError, ownership, plan, suppliers::unsupported_by};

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
    pub(super) releases: BTreeMap<String, Artifact>,
    pub(super) document: Value,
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

    fn service(&self, credentials: Option<PathBuf>, limits: Limits, main: &Environment) -> Service {
        Service {
            id: ServiceId::new(self.name.clone(), Scope::System),
            program: self.current().join(EXECUTABLE).display().to_string(),
            arguments: vec!["internal".to_owned(), "controller".to_owned(), self.document().display().to_string()],
            environment_file: credentials,
            working_directory: Some(self.root.clone()),
            limits,
            start: Start::Boot,
            restart: Restart::OnFailure,
            stop: Stop { signal: None, within: main.lease },
            ..
        }
    }

    pub(super) async fn stage(
        &self,
        machine: &Machine,
        configuration: &Configuration,
        engine: &str,
        place: impl AsyncFn(&str, &Path) -> Result<(), DeploymentError>,
    ) -> Result<PathBuf, DeploymentError> {
        let revision = Path::new(REVISIONS).join(Fingerprint::of(configuration)?.to_string());
        let folder = self.root.join(&revision);
        let checksums = configuration.releases.iter().map(|(asset, artifact)| format!("{}  {asset}\n", hex::encode(artifact.sha256))).join("");
        for asset in configuration.releases.keys() {
            let file = if asset == engine { EXECUTABLE } else { asset };
            place(asset, &folder.join(file)).await?;
        }
        machine.write(&folder.join(bootstrap::CHECKSUMS), checksums.as_bytes(), 0o644, Privilege::Root).await?;
        machine.write(&folder.join(CONFIGURATION), &serde_json::to_vec(configuration)?, 0o600, Privilege::Root).await?;
        Ok(revision)
    }

    pub(super) async fn activate(&self, machine: &Machine, revision: &Path) -> Result<(), DeploymentError> { Ok(machine.link(revision, &self.current(), Privilege::Root).await?) }

    pub(super) async fn prune(&self) -> Result<(), DeploymentError> {
        let machine = Machine::Local;
        let cleaning = async {
            let current = fs_err::tokio::read_link(self.current()).await?;
            let mut revisions = fs_err::tokio::read_dir(self.root.join(REVISIONS)).await?;
            while let Some(revision) = revisions.next_entry().await? {
                let old = Path::new(REVISIONS).join(revision.file_name()) != current;
                OptionFuture::from(old.then(|| fs_err::tokio::remove_dir_all(revision.path()))).await.transpose()?;
            }
            Ok(())
        };
        machine.while_locked(&self.lock, Privilege::Root, cleaning, DeploymentError::from).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn service_id(project: &Project) -> ServiceId { ServiceId::new(service_name(&format!("controller-{project}")), Scope::System) }

async fn destination(operator: &Operator<'_>, machine: &Name) -> Result<(Machine, bootstrap::Destination), DeploymentError> {
    let named = operator.environment.ok_or_else(|| unsupported_by(machine, "controller installation needs a named environment"))?;
    let target = named.machines.iter().find(|declared| declared.id.name() == machine).ok_or_else(|| unsupported_by(machine, format!("{} declares no machine with this name", named.id)))?;
    let connection = operator.connections(named).client(target, &operator.state().await?).await?;
    let reached = Machine::from(connection);
    let platform = bootstrap::destination(&reached, machine).await?;
    Ok((reached, platform))
}

fn absolute(path: Option<PathBuf>) -> Result<Option<PathBuf>, DeploymentError> {
    path.map(|path| {
        (path.is_absolute() && path.to_str().is_some())
            .ok_or_else(|| DeploymentError::Destination { name: path.display().to_string(), reason: "state an absolute UTF-8 path on the controller machine".to_owned() })?;
        Ok(path)
    })
    .transpose()
}

fn require_workspace(document: &Document, environment: &Name, missing: Option<&Name>) -> Result<(), DeploymentError> {
    let sources = document.secret_sources(Some(plan::environment(document, environment)?));
    let sealed = [sources.application, sources.suppliers, sources.state].into_iter().find_map(|source| match source {
        Source::Sealed { file, .. } => Some(file),
        _ => None,
    });
    missing.zip(sealed).map_or(Ok(()), |(machine, file)| Err(unsupported_by(machine, format!("install with a controller workspace holding the sealed file `{}`", file.display()))))
}

impl From<&Release> for Artifact {
    fn from(release: &Release) -> Self { Self { version: release.version.clone(), sha256: release.checksum() } }
}

// --- [INSTALLATION]

pub async fn install(run: &Run, definition: &Definition, host: &Host, request: Install) -> Result<Status, DeploymentError> {
    let Install { environment, machine, credentials, workspace, memory, cpus, files } = request;
    let scope = zirbana_state::Scope::default().reading([Address::from(&machine), crate::state::environment()]);
    let limits = Limits { memory: memory.map(|size| size.0), cpus, files };
    let machine = machine.name();
    let (credentials, workspace) = (absolute(credentials)?, absolute(workspace)?);
    let document = definition.document();
    shared(document, &environment)?;
    let named = plan::environment(document, &environment)?;
    let has_workspace = workspace.is_some();
    require_workspace(document, &environment, (!has_workspace).then_some(machine))?;
    let operator = Operator::connecting(run, document, Some(named), host);
    operator
        .claimed(run, scope, "install controller", async |claim| {
            let paths = Installation::new(document, &environment);
            let (reached, platform) = run.bounded(async || destination(&operator, machine).await).await?;
            let services = manager(reached, &platform.home);
            let node = &services.machine;
            let (_, asset) = bootstrap::linux(machine, &platform.architecture)?;
            let bundle = run.bounded(async || Release::bundle(node, machine, &host.engine, |file| asset == file).await).await?;
            let fleet = Fleet::new(operator.store().await?.environment(&environment)).await?;
            let location = fleet.location.ok_or_else(|| StateFailure::conflict(&fleet.main, "lost its state during controller installation"))?;
            fleet
                .change(run, host, async |held, key, mut enrollment| {
                    let installing = async {
                        let before = node.read(&paths.document(), Privilege::Root).await?;
                        let prior = before.as_deref().and_then(|prior| zirbana::decoding::read::<Configuration>(prior).ok());
                        let id = enrollment
                            .machines
                            .get(machine)
                            .zip(prior.as_ref())
                            .filter(|(member, prior)| fleet.installed(member) && member.asset == asset && prior.machine == *machine && prior.environment == environment && prior.member == member.id)
                            .map_or_else(Uuid::new_v4, |(member, _)| member.id);
                        let configuration = Configuration {
                            environment: environment.clone(),
                            machine: machine.clone(),
                            member: id,
                            releases: bundle.iter().map(|(file, release)| (file.clone(), Artifact::from(release))).collect(),
                            document: definition.value()?,
                            workspace,
                            credentials: credentials.clone(),
                        };
                        let restart = prior.as_ref() != Some(&configuration);
                        let placing = async |file: &str, path: &Path| {
                            let release = bundle.get(file).ok_or_else(|| StateFailure::conflict(&paths.root.display(), format_args!("has no engine asset `{file}`")))?;
                            release.place(node, path, Privilege::Root).await.map_err(DeploymentError::from)
                        };
                        let revision = paths.stage(node, &configuration, asset, placing).await?;
                        claim.admit().await?;
                        held.require_current().await?;
                        paths.activate(node, &revision).await?;
                        let first = fleet.session(&enrollment).is_none().then(async || {
                            let next = *enrollment.pending.get_or_insert_with(Uuid::new_v4);
                            enrollment.desired = None;
                            held.set(key.clone(), Some(enrollment.clone())).await?;
                            require_controller(&operator, &claim.state(), Membership::Set(Some(next)), fleet.main.lease, claim.require_current(), held).await?;
                            enrollment.id = next;
                            enrollment.pending = None;
                            Ok::<_, DeploymentError>(())
                        });
                        OptionFuture::from(first).await.transpose().map_err(|error| error.during("require the first controller heartbeat"))?;
                        enrollment.machines.insert(machine.clone(), Member { id, location, asset: asset.to_owned(), workspace: has_workspace });
                        held.set(key, Some(enrollment)).await?;
                        reconcile(run, &paths, &services, &[paths.service(credentials, limits, &fleet.main)], restart)
                            .await
                            .map_err(|error| error.during(format!("start the enrolled controller on {machine}. Repeat controller install to resume")))
                    };
                    run.bounded(async || node.while_locked(&paths.lock, Privilege::Root, installing, DeploymentError::from).await).await
                })
                .await?;
            fleet.status(run, &environment).await
        })
        .await
}

async fn reconcile(run: &Run, paths: &Installation, services: &ServiceManager, wanted: &[Service], restart: bool) -> Result<(), DeploymentError> {
    services.recover(&paths.name, run.parallel).await?;
    let observed = services.observe(&paths.name, wanted).await?;
    let plan = services.plan(&paths.name, wanted, &observed)?;
    let acts = plan.stages().flatten().any(|change| matches!(change.action, Action::Start(_) | Action::Restart(_)));
    services.apply(&plan, run.parallel).await?;
    let restarting = (restart && !acts).then(async || services.control(&ServiceId::new(paths.name.clone(), Scope::System), Control::Restart).await);
    OptionFuture::from(restarting).await.transpose()?;
    Ok(())
}

// --- [PUBLICATION]

pub async fn status(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Status, DeploymentError> {
    run.bounded(async || Fleet::open(run, document, environment, host).await?.status(run, environment).await).await
}

pub async fn update(run: &Run, definition: &Definition, environment: &Name, host: &Host) -> Result<Status, DeploymentError> {
    let fleet = Fleet::open(run, definition.document(), environment, host).await?;
    publication(run, host, &fleet, async |claim| publish(run, definition, environment, host, &fleet, claim).await).await?;
    fleet.status(run, environment).await
}

async fn publication(run: &Run, host: &Host, fleet: &Fleet, work: impl AsyncFnOnce(&Claim<String, ()>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let publisher = Environment { key: None, ..fleet.enrollment.partition(PUBLICATION) };
    let holder = host.claimant("manage controller engines");
    let claim = run.bounded(async || publisher.claim::<String, ()>(zirbana_state::Scope::everything(), &holder).await.map_err(DeploymentError::from)).await?;
    let result = work(&claim).await;
    let pruned = fleet.prune(&claim).await;
    DeploymentError::cleaned(DeploymentError::cleaned(result, pruned), claim.release().await.map_err(Into::into))
}

async fn publish(run: &Run, definition: &Definition, environment: &Name, host: &Host, fleet: &Fleet, claim: &Claim<String, ()>) -> Result<(), DeploymentError> {
    let before = fleet.read().await?;
    let installed = |member: &Member| fleet.installed(member);
    before.machines.values().any(installed).ok_or_else(|| unsupported_by(environment, "install a controller before requesting an engine update"))?;
    let version = Version::VERSION;
    let workspace = |roster: &Enrollment| {
        let missing = roster.machines.iter().find(|(_, member)| installed(member) && !member.workspace).map(|(name, _)| name);
        require_workspace(definition.document(), environment, missing)
    };
    workspace(&before)?;
    let required = |file: &str| before.machines.values().any(|member| installed(member) && member.asset == file);
    let bundle = run.bounded(async || Release::bundle(&Machine::Local, environment, &host.engine, required).await).await?;
    let releasing = stream::iter(bundle).then(async |(file, release)| {
        let artifact = Artifact::from(&release);
        let key = artifact.key(&fleet.enrollment);
        let store = &fleet.enrollment.store;
        if store.read(&key).await.map_err(StateFailure::from)?.is_none() {
            let bytes = release.read().await?.into();
            claim.require_current().await?;
            write_confirmed(&**store, &key, None, &bytes).await.map_err(StateFailure::from)?.ok_or_else(|| StateFailure::conflict(&key, "holds a different engine"))?;
        }
        Ok::<_, DeploymentError>((file, artifact))
    });
    let releases = run.bounded(async || releasing.try_collect::<BTreeMap<_, _>>().await).await?;
    let desired = Update { version: version.to_owned(), document: definition.value()?, releases };
    claim.require_current().await?;
    fleet
        .change(run, host, async |held, key, mut enrollment| {
            workspace(&enrollment)?;
            let is_covered = enrollment.machines.values().any(installed) && enrollment.machines.values().all(|member| !installed(member) || desired.releases.contains_key(&member.asset));
            is_covered.ok_or_else(|| unsupported_by(environment, "controller enrollment changed while preparing the engine release. Request the update again"))?;
            enrollment.desired = Some(desired);
            held.set(key, Some(enrollment)).await?;
            Ok(())
        })
        .await
}

// --- [WITHDRAWAL]

pub async fn remove(run: &Run, document: &Document, environment: &Name, machine: &Name, host: &Host) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
    shared(document, environment)?;
    let named = plan::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let paths = Installation::new(document, environment);
    let scope = zirbana_state::Scope::default().reading([crate::state::environment()]);
    let (fleet, failure) = operator
        .claimed(run, scope, "remove controller", async |claim| {
            let fleet = Fleet::new(operator.store().await?.environment(environment)).await?;
            let withdrawal = publication(run, host, &fleet, async |_| {
                fleet
                    .change(run, host, async |held, key, mut enrollment| {
                        let Some(_) = held.found().get(&key) else { return Ok(()) };
                        enrollment.machines.remove(machine);
                        let current = fleet.session(&enrollment);
                        enrollment.desired = current.and(enrollment.desired);
                        let empty = enrollment.machines.is_empty();
                        let withdrawing = Membership::Withdraw { id: enrollment.id, pending: enrollment.pending };
                        claim.admit().await?;
                        held.set(key.clone(), Some(enrollment)).await?;
                        let clear = current.is_none().then(async || {
                            run.bounded(async || require_controller(&operator, &claim.state(), withdrawing, fleet.main.lease, claim.require_current(), held).await).await?;
                            OptionFuture::from(empty.then(|| held.set(key, None))).await.transpose()?;
                            Ok::<_, DeploymentError>(())
                        });
                        OptionFuture::from(clear).await.transpose().map(drop).map_err(|error| error.during("withdraw the last controller heartbeat"))
                    })
                    .await
            })
            .await;
            let failure = match withdrawal {
                Ok(()) => None,
                Err(error) => match fleet.read().await {
                    Err(unread) => return Err(error.cleanup(unread)),
                    Ok(roster) if roster.machines.contains_key(machine) => return Err(error),
                    Ok(_) => Some(error),
                },
            };
            Ok((fleet, failure))
        })
        .await?;
    let removed = run
        .bounded(async || {
            let (node, platform) = destination(&operator, machine).await?;
            let services = manager(node, &platform.home);
            let removing = async {
                let reinstalled = fleet.read().await?.machines.contains_key(machine);
                (!reinstalled).ok_or_else(|| unsupported_by(machine, "a new controller installation replaced the removed one"))?;
                reconcile(run, &paths, &services, &[], false).await?;
                Ok(services.machine.remove(&paths.root, Privilege::Root).await?)
            };
            services.machine.while_locked(&paths.lock, Privilege::Root, removing, DeploymentError::from).await
        })
        .await;
    let failure = DeploymentError::all(failure.into_iter().chain(removed.err())).err();
    match (fleet.status(run, environment).await, failure) {
        (Ok(status), failure) => Ok((status, failure)),
        (Err(unread), Some(error)) => Err(error.cleanup(unread)),
        (Err(unread), None) => Err(unread),
    }
}
