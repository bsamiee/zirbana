use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use uuid::Uuid;
use walkdir::WalkDir;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana::secrets::{Resolved, Source};
use zirbana_filesystem::existing;
use zirbana_machine::Machine;
use zirbana_machine::files::{self, Content, Node};
use zirbana_service_manager::supervision::{self, Restart, Stop};
use zirbana_service_manager::{Control, Readiness, Service, ServiceId, ServiceManager, Trigger};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Claim, Scope, StateFailure};

use super::{Controller, Exit, Status};
use crate::errors::failure::report;
use crate::host::Run;
use crate::host::engine::{CHECKSUMS, Platform, Release};
use crate::host::paths::{EngineHome, Location};
use crate::machines::bootstrap::destination;
use crate::machines::daemons::service_name;
use crate::operator::{Claimed, Operator};
use crate::state::controllers::{Artifact, Bundle, Enrollment, Fleet, Member, Role, RunningEngine, Server, Settings, Trial, Update};
use crate::state::{Snapshot, environment_address};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Configuration {
    pub(super) environment: Name,
    pub(super) member: Uuid,
    pub(super) bundle: Bundle,
    pub(super) settings: Settings,
}

pub(super) struct Installation {
    pub(super) root: PathBuf,
    lock: PathBuf,
    name: String,
}

impl Installation {
    const CONFIGURATION: &str = "document.json";
    const REVISIONS: &str = "revisions";
    const TRIAL: &str = "trial.json";

    pub(super) fn new(operator: &Operator<'_>) -> Self {
        let root = EngineHome::System.path(Location::Controllers).join(&operator.project.name);
        let lock = root.with_added_extension("lock");
        Self { root, lock, name: service_name(&format!("controller-{}", operator.project)) }
    }

    pub(super) fn document(&self) -> PathBuf { self.current().join(Self::CONFIGURATION) }

    async fn stage(&self, machine: &Machine, configuration: &Configuration, place: impl AsyncFn(&str, &Path) -> Result<(), DeploymentError>) -> Result<PathBuf, DeploymentError> {
        let revision = Path::new(Self::REVISIONS).join(Fingerprint::of(configuration)?.to_string());
        let folder = self.root.join(&revision);
        let checksums = configuration.bundle.engines.iter().map(|(asset, artifact)| format!("{}  {asset}\n", hex::encode(artifact.sha256))).join("");
        let engines = configuration.bundle.engines.iter().map(|(asset, engine)| {
            let installed = EngineHome::System.path(Location::Engine { version: &engine.version });
            (asset, engine, [folder.join(asset), self.current().join(asset), installed])
        });
        let engines = engines.collect::<Vec<_>>();
        let digests = machine.root().contents::<[u8; 32]>(engines.iter().flat_map(|(.., files)| files)).await?;
        for (asset, engine, files @ [staged, ..]) in &engines {
            match files.iter().find(|file| digests.get(*file) == Some(&engine.sha256)) {
                Some(present) if present == staged => (),
                Some(source) if machine.root().place([(staged.as_path(), Content::Copy(source.clone()))]).await?.contains(staged) => (),
                Some(_) | None => place(asset, staged).await?,
            }
        }
        let checksums = (folder.join(CHECKSUMS), Content::file(checksums, 0o644));
        let configuration = (folder.join(Self::CONFIGURATION), Content::file(serde_json::to_vec(configuration)?, 0o600));
        machine.root().place([checksums, configuration]).await?;
        Ok(revision)
    }

    async fn activate(&self, machine: &Machine, revision: &Path) -> Result<(), DeploymentError> {
        Ok(machine.root().place([(self.current(), Content::Link(revision.into())), (self.root.join(Self::TRIAL), Content::Absent)]).await.map(drop)?)
    }

    async fn prune(&self) -> Result<(), DeploymentError> {
        let current = self.root.join(fs_err::tokio::read_link(self.current()).await?);
        let mut revisions = fs_err::tokio::read_dir(self.root.join(Self::REVISIONS)).await?;
        while let Some(revision) = revisions.next_entry().await? {
            if revision.path() != current {
                fs_err::tokio::remove_dir_all(revision.path()).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn trial(&self) -> io::Result<Option<Trial>> {
        let recorded = existing(fs_err::tokio::read(self.root.join(Self::TRIAL)).await)?;
        Ok(recorded.and_then(|contents| zirbana::decoding::read(&contents).ok()))
    }

    fn current(&self) -> PathBuf { self.root.join("current") }
}

struct Seat<'run> {
    fleet: &'run Fleet,
    machine: &'run Id<{ Kind::Machine }>,
    installation: Installation,
    services: ServiceManager,
    asset: &'static str,
    host_key: String,
}

impl<'run> Seat<'run> {
    async fn reach(operator: &Operator<'_>, fleet: &'run Fleet, machine: &'run Id<{ Kind::Machine }>, state: &Snapshot, claimed: Option<&Claimed<'_>>) -> Result<Self, DeploymentError> {
        let declared = operator.require(machine)?;
        let client = operator.client(declared, state).await?;
        let host_key = match claimed {
            Some(claimed) => claimed.enroll(declared, state, &client).await?,
            None => client.host_key().to_string(),
        };
        let (services, architecture) = destination(client.into(), machine.name()).await?;
        let Platform { asset, .. } = Platform::linux(machine.name(), &architecture)?;
        Ok(Self { fleet, machine, installation: Installation::new(operator), services, asset, host_key })
    }

    async fn install(&self, record: &Claim<String, Enrollment>, enrollment: Enrollment, configuration: &Configuration, engines: &BTreeMap<String, Release>) -> Result<Enrollment, DeploymentError> {
        let Self { fleet, machine, installation, services, asset, host_key } = self;
        let (node, lease) = (&services.machine, fleet.main.lease);
        let location = fleet.location.ok_or_else(|| StateFailure::conflict(&fleet.main, "lost its state during controller installation"))?;
        let (id, settings, since) = (configuration.member, configuration.settings.clone(), fleet.main.time().await?);
        let member = Member { id, location, since, host_key: host_key.clone(), asset: (*asset).to_owned(), settings };
        let session = fleet.session(&enrollment);
        let machines = enrollment.machines.into_iter().chain([((*machine).clone(), member)]).collect();
        let enrollment = Enrollment { session: session.map_or_else(Uuid::new_v4, |session| session.id), machines, desired: enrollment.desired.filter(|_| session.is_some()) };
        let place = async |file: &str, path: &Path| {
            let release = engines.get(file).ok_or_else(|| StateFailure::conflict(&installation.root.display(), format_args!("has no engine asset `{file}`")))?;
            release.place(&node.root(), path).await.map_err(DeploymentError::from)
        };
        let starting = async {
            let revision = installation.stage(node, configuration, place).await?;
            let present = node.root().observe::<()>([installation.current()]).await?.into_values();
            let former = present.filter_map(|node| if let Node::Link { target, .. } = node { Some(target) } else { None }).find(|former| *former != revision);
            let service = Service {
                id: ServiceId::new(installation.name.clone(), supervision::Scope::System),
                program: installation.current().join(asset).display().to_string(),
                arguments: vec!["internal".to_owned(), "controller".to_owned(), installation.document().display().to_string()],
                environment_file: configuration.settings.credentials.clone(),
                working_directory: Some(installation.root.clone()),
                limits: configuration.settings.limits,
                trigger: Trigger::Continuous { restart: Restart::OnFailure, readiness: Some(Readiness::Notify { within: lease }), .. },
                stop: Stop { signal: None, within: lease },
                ..
            };
            let start = async |revision: &Path, unit: Option<&Service>| {
                installation.activate(node, revision).await?;
                OptionFuture::from(unit.map(|unit| services.install(unit))).await.transpose()?;
                if former.is_some() { Ok(services.control(&service.id, Control::Restart).await?) } else { Ok::<_, DeploymentError>(()) }
            };
            record.set(String::new(), Some(enrollment.clone())).await?;
            let Err(failure) = start(revision.as_path(), Some(&service)).await else { return Ok(()) };
            let returned = if let Some(former) = &former { start(former.as_path(), None).await.map_err(during("start the former controller")) } else { Ok(()) };
            DeploymentError::cleaned(Err(failure), returned)
        };
        node.root().while_locked(&installation.lock, starting).await??;
        Ok(enrollment)
    }
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[serde(tag = "state")]
pub enum Request {
    #[display("")]
    Fulfilled,
    #[display("")]
    Refused,
    #[display(", asked to follow with engine {version} and its definition")]
    Open { version: String },
    #[display(", stays as it is: {reason}")]
    Withheld { reason: String },
}

impl Request {
    pub(super) fn new(update: &Update, member: &Member, engine: Option<&RunningEngine>) -> Self {
        let is_refused = |trial: &Trial| trial.bundle == update.fingerprint && !trial.is_underway();
        match (&update.sealed, engine, update.bundle.version(&member.asset)) {
            (Some(file), ..) if member.settings.workspace.is_none() => Self::Withheld { reason: format!("its controller has no workspace for the sealed file `{file}`") },
            (_, Some(engine), _) if engine.bundle == update.fingerprint => Self::Fulfilled,
            (_, Some(engine), _) if engine.trial.as_ref().is_some_and(is_refused) => Self::Refused,
            (.., Some(version)) => Self::Open { version: version.to_owned() },
            (.., None) => Self::Withheld { reason: format!("whoever asked the controllers to follow has no engine `{}`", member.asset) },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENROLLMENT]

impl Operator<'_> {
    pub async fn install_controller(&self, machine: &Id<{ Kind::Machine }>, settings: Settings) -> Result<Status, DeploymentError> {
        let relative = settings.credentials.iter().chain(&settings.workspace).find(|path| !path.is_absolute() || path.to_str().is_none());
        relative.map_or(Ok(()), |path| Err(DeploymentError::refused(path.display(), "state an absolute UTF-8 path on the controller machine")))?;
        let (scope, sealed) = (Scope::write([Address::from(machine)]).reading([environment_address()]), require_workspace(self, [(machine, &settings)])?);
        let installing = async |claimed: &Claimed<'_>| {
            let fleet = self.controller_fleet().await?;
            let seat = self.run.bounded(async || Seat::reach(self, &fleet, machine, &claimed.state(), Some(claimed)).await).await?;
            let installing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
                let others = fleet.members(&enrollment).filter(|(enrolled, _)| *enrolled != machine).map(|(_, member)| member.asset.clone()).collect::<BTreeSet<_>>();
                let every = self.host.engine.releases(machine.name(), |asset| asset == seat.asset || others.contains(asset)).await;
                let engines = match every {
                    Err(error) if !error.class().is_transient() => self.host.engine.releases(machine.name(), |asset| asset == seat.asset).await?,
                    every => every?,
                };
                let bundle = Bundle::new(self.document, &engines).await?;
                let member = fleet.member(&enrollment, machine).filter(|member| member.host_key == seat.host_key).map_or_else(Uuid::new_v4, |member| member.id);
                let configuration = Configuration { environment: self.name().clone(), member, bundle: bundle.clone(), settings };
                let installed = seat.install(record, enrollment, &configuration, &engines).await;
                let enrollment = installed.map_err(during(format_args!("start the enrolled controller on {machine}. Repeat controller install to resume")))?;
                if enrollment.desired.as_ref().is_some_and(|update| update.bundle == bundle) {
                    return Ok(());
                }
                let requested = enrollment.request(record, bundle, engines.iter().filter(|_| !others.is_empty()), sealed).await;
                requested.map_err(during("ask the other controllers to follow. Repeat controller install to resume"))
            };
            let untold = claimed.change_controllers(&fleet, async |record, enrollment| self.run.bounded(async || installing(record, enrollment).await).await).await?;
            untold.into_iter().for_each(|failure| tracing::warn!(error = %failure, "the leader tells it once it answers"));
            self.controllers().await
        };
        self.claimed(scope, "install controller", installing).await
    }

    pub async fn update_controllers(&self) -> Result<Status, DeploymentError> {
        let fleet = self.controller_fleet().await?;
        let requesting = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
            let assets = fleet.members(&enrollment).map(|(_, member)| member.asset.as_str()).collect::<BTreeSet<_>>();
            (!assets.is_empty()).ok_or_else(|| DeploymentError::refused(self.name(), "install a controller before requesting an engine update"))?;
            let sealed = require_workspace(self, fleet.members(&enrollment).map(|(machine, member)| (machine, &member.settings)))?;
            let requesting = async || {
                let engines = self.host.engine.releases(self.name(), |asset| assets.contains(asset)).await?;
                let bundle = Bundle::new(self.document, &engines).await?;
                enrollment.clone().request(record, bundle, &engines, sealed).await
            };
            self.run.bounded(requesting).await
        };
        fleet.change(self, requesting).await?;
        self.controllers().await
    }

    pub async fn remove_controller(&self, machine: &Id<{ Kind::Machine }>) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let fleet = self.controller_fleet().await?;
        let untold = self.withdraw_controllers(&fleet, &BTreeSet::from([machine.clone()])).await?;
        let uninstalling = async || {
            let Seat { services, installation, .. } = Seat::reach(self, &fleet, machine, &self.state().await?, None).await?;
            let uninstalling = async {
                let is_reinstalled = fleet.read().await?.machines.contains_key(machine);
                (!is_reinstalled).ok_or_else(|| DeploymentError::refused(machine.name(), "a new controller installation replaced the removed one"))?;
                services.uninstall(&installation.name).await?;
                Ok(services.machine.root().place([(installation.root.as_path(), Content::Absent)]).await.map(drop)?)
            };
            services.machine.root().while_locked(&installation.lock, uninstalling).await?
        };
        let uninstalled = self.run.bounded(uninstalling).await;
        let failure = DeploymentError::all(untold.into_iter().chain(uninstalled.err())).err();
        let status = self.controllers().await.map_err(|unread| failure.iter().cloned().fold(unread, |unread, failure| failure.beside(unread)))?;
        Ok((status, failure))
    }

    async fn withdraw_controllers(&self, fleet: &Fleet, leaving: &BTreeSet<Id<{ Kind::Machine }>>) -> Result<Vec<DeploymentError>, DeploymentError> {
        if leaving.is_empty() {
            return Ok(Vec::new());
        }
        let withdrawing = async |claimed: &Claimed<'_>| {
            let changing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
                let machines = enrollment.machines.into_iter().filter(|(machine, _)| !leaving.contains(machine)).collect::<BTreeMap<_, _>>();
                let left = (!machines.is_empty()).then_some(Enrollment { machines, ..enrollment });
                Ok::<_, DeploymentError>(record.set(String::new(), left).await?)
            };
            let untold = claimed.change_controllers(fleet, changing).await?;
            Ok(untold.into_iter().map(|error| error.during("withdraw the last controller. Repeat it once the monitor answers, or apply")).collect())
        };
        self.claimed(Scope::default().reading([environment_address()]), "withdraw controllers", withdrawing).await
    }
}

impl Controller {
    pub(super) async fn attend(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let fleet = &self.fleet;
        let enrollment = fleet.read().await?;
        let has_left = |machine: &Id<{ Kind::Machine }>| operator.require(machine).is_err() && state.declared.as_deref().is_some_and(|former| former.machines.find(machine).is_some());
        let server = |machine: &Id<{ Kind::Machine }>, member: &Member| if has_left(machine) { Server::Gone } else { member.server(machine, state) };
        let found = |wanted: Server| fleet.members(&enrollment).filter(|(machine, member)| server(machine, member) == wanted).map(|(machine, _)| machine.clone()).collect::<BTreeSet<_>>();
        let (gone, replaced) = (found(Server::Gone), found(Server::Replaced));
        let withdrawn = operator.withdraw_controllers(fleet, &gone).await.and_then(DeploymentError::all);
        let returning = replaced.iter().map(async |machine| operator.run.bounded(async || self.install_again(operator, machine, state).await).await.map_err(|error| error.at(machine)));
        DeploymentError::collected([DeploymentError::in_turn(returning).await, withdrawn])
    }

    async fn install_again(&self, operator: &Operator<'_>, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
        let fleet = &self.fleet;
        let seat = Seat::reach(operator, fleet, machine, state, None).await?;
        let is_there = state.hosts.get(machine) == Some(&seat.host_key);
        is_there.ok_or_else(|| DeploymentError::waiting(format_args!("an `apply` gives {machine} a new server, and the definition in force still leads to the former one")))?;
        let bundle = &self.configuration.bundle;
        let engines = operator.host.engine.releases(machine.name(), |asset| bundle.engines.contains_key(asset)).await?;
        let returning = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
            let Some(former) = fleet.member(&enrollment, machine).filter(|member| member.server(machine, state) == Server::Replaced).cloned() else { return Ok(()) };
            let (own, wanted) = (&self.configuration.settings, &former.settings);
            let pairs = [(&own.credentials, &wanted.credentials), (&own.workspace, &wanted.workspace)].into_iter().filter_map(|(own, wanted)| Some(own.clone().zip(Some(wanted.clone()?))));
            let lacking = "its controller had a credential file or workspace of which this controller has none to copy. Run `zirbana controller install` for it";
            let pairs = pairs.collect::<Option<Vec<_>>>().ok_or_else(|| DeploymentError::refused(machine.name(), lacking))?;
            let reading = spawn_blocking(move || pairs.iter().map(|(source, destination)| placements(source, destination)).flatten_ok().collect::<io::Result<Vec<_>>>());
            seat.services.machine.root().place(reading.await.map_err(io::Error::from)??).await?;
            let configuration = Configuration { member: Uuid::new_v4(), settings: former.settings, ..self.configuration.clone() };
            seat.install(record, enrollment, &configuration, &engines).await?;
            tracing::info!(%machine, "installed the controller of a replaced machine again");
            Ok(())
        };
        fleet.change(operator, returning).await
    }
}

impl Claimed<'_> {
    async fn change_controllers(
        &self,
        fleet: &Fleet,
        change: impl AsyncFnOnce(&Claim<String, Enrollment>, Enrollment) -> Result<(), DeploymentError>,
    ) -> Result<Vec<DeploymentError>, DeploymentError> {
        let changing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
            let former = fleet.session(&enrollment);
            let changed = change(record, enrollment).await;
            let session = record.state().get(&String::new()).and_then(|enrollment| fleet.session(enrollment));
            let current = async || {
                self.claim.require_current().await?;
                record.require_current().await
            };
            let untold = if session.is_some() && session == former { Vec::new() } else { self.monitors(&self.state()).tell_leadership(session, current).await };
            changed.map(|()| untold)
        };
        fleet.change(self, changing).await
    }
}

impl Fleet {
    async fn change<T>(&self, operator: &Operator<'_>, change: impl AsyncFnOnce(&Claim<String, Enrollment>, Enrollment) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let holder = operator.run.claimant("manage controllers");
        let changing = self.enrollment.claim_until::<String, Enrollment>(Scope::everything(), &holder, operator.run.interrupted()).await?.during(async |claim| {
            let changed = change(claim, claim.found().get(&String::new()).cloned().unwrap_or_default()).await?;
            self.prune(claim).await?;
            Ok(changed)
        });
        changing.await
    }
}

impl Bundle {
    async fn new(document: &Document, engines: &BTreeMap<String, Release>) -> Result<Self, DeploymentError> {
        let artifacts = stream::iter(engines).then(async |(asset, release)| Ok::<_, DeploymentError>((asset.clone(), Artifact { version: release.version.clone(), sha256: release.sha256().await? })));
        Ok(Self { document: serde_json::to_value(document)?, engines: artifacts.try_collect().await? })
    }
}

impl Enrollment {
    async fn request(self, record: &Claim<String, Self>, bundle: Bundle, engines: impl IntoIterator<Item = (&String, &Release)>, sealed: Option<String>) -> Result<(), DeploymentError> {
        let saving = stream::iter(engines).then(async |(asset, release)| {
            let stored = self.desired.as_ref().and_then(|update| Some((update.bundle.engines.get(asset)?, update.blobs.get(asset)?)));
            let blob = match stored.filter(|(engine, _)| bundle.engines.get(asset).is_some_and(|wanted| wanted.sha256 == engine.sha256)) {
                Some((_, blob)) => blob.clone(),
                None => record.attach(&String::new(), release.read().await?).await?,
            };
            Ok::<_, DeploymentError>((asset.clone(), blob))
        });
        let (fingerprint, blobs) = (Fingerprint::of(&bundle)?, saving.try_collect().await?);
        Ok(record.set(String::new(), Some(Self { desired: Some(Update { fingerprint, bundle, blobs, sealed }), ..self })).await?)
    }
}

fn require_workspace<'fleet>(operator: &Operator<'_>, controllers: impl IntoIterator<Item = (&'fleet Id<{ Kind::Machine }>, &'fleet Settings)>) -> Result<Option<String>, DeploymentError> {
    let Resolved { application, suppliers, state, exchange } = operator.secret_sources();
    let sealed = [application, suppliers, state, exchange].into_iter().find_map(|source| if let Source::Sealed { file, .. } = source { Some(file.display().to_string()) } else { None });
    let lacking = controllers.into_iter().find(|(_, settings)| settings.workspace.is_none()).zip(sealed.as_ref());
    lacking.map_or(Ok(()), |((machine, _), file)| Err(DeploymentError::refused(machine.name(), format!("install with a controller workspace holding the sealed file `{file}`"))))?;
    Ok(sealed)
}

fn placements(source: &Path, destination: &Path) -> io::Result<Vec<(PathBuf, Content)>> {
    let entries = WalkDir::new(source).into_iter().filter_ok(|entry| entry.file_type().is_file() || entry.file_type().is_symlink());
    let placements = entries.map(|entry| {
        let entry = entry?;
        let below = entry.path().strip_prefix(source).map_err(io::Error::other)?;
        let path = destination.components().chain(below.components()).collect::<PathBuf>();
        let content = if entry.file_type().is_symlink() {
            Content::Link(fs_err::read_link(entry.path())?)
        } else {
            let mode = fs_err::metadata(entry.path())?.permissions().mode() & 0o7777;
            Content::File { source: files::Source::File(entry.into_path()), mode, .. }
        };
        Ok::<_, io::Error>((path, content))
    });
    placements.collect()
}

// --- [UPDATES]

pub fn next(members: &BTreeMap<Id<{ Kind::Machine }>, (Role, Request)>) -> Option<&Id<{ Kind::Machine }>> {
    let is_refused = members.values().any(|(_, request)| *request == Request::Refused);
    let waiting = members.iter().filter(|(_, (role, request))| !is_refused && *role != Role::Offline && matches!(request, Request::Open { .. }));
    waiting.min_by_key(|(machine, (role, _))| (*role, *machine)).map(|(machine, _)| machine)
}

impl Controller {
    pub(super) async fn update(&self, run: &Run, enrollment: &Enrollment) -> Result<Option<Exit>, DeploymentError> {
        let locked = async || Machine::LOCAL.root().while_locked(&self.installation.lock, self.follow(run, enrollment)).await?;
        let updated = run.renewed().within(self.document.timeout).bounded(locked).await;
        DeploymentError::cleaned(updated, self.forget_trial().await)
    }

    pub(super) async fn forget_trial(&self) -> Result<(), DeploymentError> {
        let is_underway = self.trial.borrow().as_ref().is_some_and(Trial::is_underway);
        if is_underway { self.settle(None).await } else { Ok(()) }
    }

    async fn follow(&self, run: &Run, enrollment: &Enrollment) -> Result<Option<Exit>, DeploymentError> {
        self.report("remove superseded controller engines", self.installation.prune().await);
        let Some(((machine, member), update)) = self.member(enrollment).zip(enrollment.desired.as_ref()) else { return Ok(None) };
        let Request::Open { version } = Request::new(update, member, Some(&self.engine(member)?)) else { return Ok(None) };
        let roster = self.fleet.roster(enrollment).await?;
        let others = roster.heartbeats().map(|(machine, member, at, heartbeat)| (machine.clone(), (roster.role(machine, at), Request::new(update, member, Some(&heartbeat.engine)))));
        let role = if self.leading.borrow().is_some() { Role::Leader } else { Role::Standby };
        let members = others.chain([(machine.clone(), (role, Request::Open { version: version.clone() }))]).collect();
        if next(&members) != Some(machine) || self.is_superseded().await? {
            return Ok(None);
        }

        let (local, installation) = (Machine::LOCAL, &self.installation);
        let trial = Trial { bundle: update.fingerprint, version, since: Timestamp::now(), refusal: None };
        let configuration = Configuration { bundle: update.bundle.clone(), ..self.configuration.clone() };
        let place = async |file: &str, path: &Path| {
            let blob = update.blobs.get(file).ok_or_else(|| StateFailure::conflict(&self.fleet.enrollment, format_args!("has no engine asset `{file}`")))?;
            let engine = Content::file(self.fleet.enrollment.open(blob).await?, 0o755);
            Ok(local.root().place([(path, engine)]).await.map(drop)?)
        };
        let revision = installation.stage(&local, &configuration, place).await?;
        self.settle(Some(trial.clone())).await?;
        let Err(refusal) = self.prove(&installation.root.join(&revision), &member.asset).await else {
            installation.activate(&local, &revision).await?;
            self.trial.send_replace(None);
            tracing::info!(%machine, version = trial.version, "activated controller engine");
            return Ok(Some(Exit::Restart));
        };
        let reason = refusal.to_string();
        self.begin_on_trial(run).await.map_err(during(format_args!("repeat what engine {} failed at: {reason}", trial.version)))?;
        tracing::warn!(%machine, version = trial.version, reason, "refused controller engine");
        self.settle(Some(Trial { refusal: Some(reason), ..trial })).await?;
        Ok(None)
    }

    async fn prove(&self, revision: &Path, asset: &str) -> Result<(), DeploymentError> {
        let (lease, engine, document) = (self.fleet.main.lease, revision.join(asset), revision.join(Installation::CONFIGURATION));
        let command = [engine.as_os_str(), "internal".as_ref(), "controller".as_ref(), "--prove".as_ref(), document.as_os_str()];
        let ended = timeout(lease, Machine::LOCAL.exec(command)).await;
        let unanswered = |_| io::Error::new(ErrorKind::TimedOut, format!("`{}` gave no answer within {lease:?}", engine.display()));
        Ok(ended.map_err(unanswered)?.map(drop)?)
    }

    async fn settle(&self, trial: Option<Trial>) -> Result<(), DeploymentError> {
        let recorded = trial.as_ref().map(serde_json::to_vec).transpose()?.map_or(Content::Absent, |contents| Content::file(contents, 0o600));
        Machine::LOCAL.root().place([(self.installation.root.join(Installation::TRIAL), recorded)]).await?;
        self.trial.send_replace(trial);
        Ok(())
    }
}
