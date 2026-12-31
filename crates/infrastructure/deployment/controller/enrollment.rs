use core::{convert, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use tokio::task::spawn_blocking;
use uuid::Uuid;
use walkdir::WalkDir;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana::secrets::{Resolved, Source};
use zirbana_machine::Machine;
use zirbana_machine::files::{self, Content};
use zirbana_service_manager::{Control, ServiceManager};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Claim, Scope, StateFailure};

use super::installation::{Configuration, Installation};
use super::{Controller, Status};
use crate::errors::both;
use crate::host::Host;
use crate::host::engine::{Platform, Release};
use crate::machines::bootstrap::destination;
use crate::operator::{Claimed, Operator};
use crate::state::controllers::{Artifact, Bundle, Enrollment, Fleet, Member, Server, Settings, Update};
use crate::state::{Snapshot, environment_address};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

struct Seat<'run> {
    machine: &'run Id<{ Kind::Machine }>,
    installation: Installation,
    services: ServiceManager,
    asset: &'static str,
    host_key: String,
}

impl<'run> Seat<'run> {
    async fn reach(operator: &Operator<'_>, machine: &'run Id<{ Kind::Machine }>, state: &Snapshot, claimed: Option<&Claimed<'_>>) -> Result<Self, DeploymentError> {
        let declared = operator.require(machine)?;
        let client = operator.client(declared, state).await?;
        let host_key = match claimed {
            Some(claimed) => claimed.enroll(declared, state, &client).await?,
            None => client.host_key().to_string(),
        };
        let (services, architecture) = destination(client.into(), machine.name()).await?;
        let Platform { asset, .. } = Platform::linux(machine.name(), &architecture)?;
        Ok(Self { machine, installation: Installation::new(operator), services, asset, host_key })
    }

    async fn install(
        &self,
        fleet: &Fleet,
        record: &Claim<String, Enrollment>,
        enrollment: Enrollment,
        configuration: &Configuration,
        engines: &BTreeMap<String, Release>,
    ) -> Result<Enrollment, DeploymentError> {
        let Self { machine, installation, services, asset, host_key } = self;
        let (node, lease) = (&services.machine, fleet.main.lease);
        let location = fleet.location.ok_or_else(|| StateFailure::conflict(&fleet.main, "lost its state during controller installation"))?;
        let (id, settings, since) = (configuration.member, configuration.settings.clone(), fleet.main.time().await?);
        let member = Member { id, location, since, host_key: host_key.clone(), asset: (*asset).to_owned(), settings, obstacle: None };
        let session = fleet.session(&enrollment);
        let machines = enrollment.machines.into_iter().chain([((*machine).clone(), member)]).collect();
        let enrollment = Enrollment { session: session.map_or_else(Uuid::new_v4, |session| session.id), machines, desired: enrollment.desired.filter(|_| session.is_some()) };
        let place = async |file: &str, path: &Path| {
            let release = engines.get(file).ok_or_else(|| StateFailure::conflict(&installation.root.display(), format_args!("has no engine asset `{file}`")))?;
            release.place(&node.root(), path).await.map_err(DeploymentError::from)
        };
        let starting = async {
            let revision = installation.stage(node, configuration, place).await?;
            let former = installation.revision(node).await?.filter(|former| *former != revision);
            record.set(String::new(), Some(enrollment.clone())).await?;
            installation.activate(node, &revision).await?;
            let service = installation.service(asset, &configuration.settings, lease);
            let restart = async || Ok::<_, DeploymentError>(services.control(&service.id, Control::Restart).await?);
            let Some(former) = former else { return Ok(services.install(&service).await?) };
            let started = async {
                services.install(&service).await?;
                restart().await
            };
            let Err(failure) = started.await else { return Ok(()) };
            let returned = async {
                installation.activate(node, &former).await?;
                restart().await.map_err(during("start the former controller"))
            };
            DeploymentError::cleaned(Err(failure), returned.await)
        };
        node.root().while_locked(&installation.lock, starting).await??;
        Ok(enrollment)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn require_absolute(path: &Path) -> Result<(), DeploymentError> {
    let is_absolute = path.is_absolute() && path.to_str().is_some();
    is_absolute.ok_or_else(|| DeploymentError::refused(path.display(), "state an absolute UTF-8 path on the controller machine"))
}

fn sealed_file(operator: &Operator<'_>) -> Option<String> {
    let Resolved { application, suppliers, state, exchange } = operator.secret_sources();
    [application, suppliers, state, exchange].into_iter().find_map(|source| if let Source::Sealed { file, .. } = source { Some(file.display().to_string()) } else { None })
}

fn require_workspace(sealed: Option<&String>, missing: Option<&Name>) -> Result<(), DeploymentError> {
    missing.zip(sealed).map_or(Ok(()), |(machine, file)| Err(DeploymentError::refused(machine, format!("install with a controller workspace holding the sealed file `{file}`"))))
}

impl Fleet {
    async fn change<T>(&self, operator: &Operator<'_>, change: impl AsyncFnOnce(&Claim<String, Enrollment>, Enrollment) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let holder = operator.host.claimant("manage controllers");
        let changing = self.enrollment.claim::<String, Enrollment>(Scope::everything(), &holder).until(operator.run.interrupted()).during(async |claim| {
            let changed = change(claim, claim.found().get(&String::new()).cloned().unwrap_or_default()).await?;
            self.prune(claim).await?;
            Ok(changed)
        });
        changing.await
    }
}

// --- [REQUESTS]

impl Bundle {
    async fn new(document: &Document, engines: &BTreeMap<String, Release>) -> Result<Self, DeploymentError> {
        let artifacts = stream::iter(engines).then(async |(asset, release)| Ok::<_, DeploymentError>((asset.clone(), Artifact { version: release.version.clone(), sha256: release.sha256().await? })));
        Ok(Self { document: serde_json::to_value(document)?, engines: artifacts.try_collect().await? })
    }
}

impl Enrollment {
    async fn request(
        self,
        record: &Claim<String, Self>,
        bundle: Bundle,
        engines: impl IntoIterator<Item = (&String, &Release)>,
        obstacle: impl Fn(&Member) -> Option<String>,
    ) -> Result<(), DeploymentError> {
        let saving = stream::iter(engines).then(async |(asset, release)| {
            let stored = self.desired.as_ref().and_then(|update| Some((update.bundle.engines.get(asset)?, update.blobs.get(asset)?)));
            let blob = match stored.filter(|(engine, _)| bundle.engines.get(asset).is_some_and(|wanted| wanted.sha256 == engine.sha256)) {
                Some((_, blob)) => blob.clone(),
                None => record.attach(&String::new(), release.read().await?).await?,
            };
            Ok::<_, DeploymentError>((asset.clone(), blob))
        });
        let (fingerprint, blobs) = (Fingerprint::of(&bundle)?, saving.try_collect().await?);
        let machines = self.machines.into_iter().map(|(machine, member)| (machine, Member { obstacle: obstacle(&member), ..member })).collect();
        Ok(record.set(String::new(), Some(Self { machines, desired: Some(Update { fingerprint, bundle, blobs }), ..self })).await?)
    }
}

async fn engines(host: &Host, machine: &Name, own: &str, others: &BTreeSet<&str>) -> Result<(BTreeMap<String, Release>, BTreeMap<String, String>), DeploymentError> {
    let engines = host.engine.releases(machine, |asset| asset == own).await?;
    let absent = others.iter().filter(|other| !engines.contains_key(**other));
    let asked = join_all(absent.map(async |other| (*other, host.engine.releases(machine, |asset| asset == *other).await))).await;
    let answers = asked.into_iter().map(|(other, found)| match found {
        Ok(found) => Ok(Either::Left(found)),
        Err(error) if error.class().is_transient() => Err(error),
        Err(error) => Ok(Either::Right((other.to_owned(), error.to_string()))),
    });
    let (found, missing): (Vec<_>, BTreeMap<_, _>) = answers.collect::<Result<Vec<_>, _>>()?.into_iter().partition_map(convert::identity);
    Ok((iter::chain(engines, found.into_iter().flatten()).collect(), missing))
}

// --- [ENROLLMENT]

impl Operator<'_> {
    pub async fn install_controller(&self, machine: &Id<{ Kind::Machine }>, settings: Settings) -> Result<Status, DeploymentError> {
        settings.credentials.iter().chain(&settings.workspace).try_for_each(|path| require_absolute(path))?;
        let (scope, sealed) = (Scope::write([Address::from(machine)]).reading([environment_address()]), sealed_file(self));
        require_workspace(sealed.as_ref(), settings.workspace.is_none().then_some(machine.name()))?;
        let installing = async |claimed: &Claimed<'_>| {
            let fleet = self.controller_fleet().await?;
            let seat = self.run.bounded(async || Seat::reach(self, machine, &claimed.state(), Some(claimed)).await).await?;
            let installing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
                let others = fleet.members(&enrollment).filter(|(enrolled, _)| *enrolled != machine).map(|(_, member)| member.asset.clone()).collect::<BTreeSet<_>>();
                let (engines, missing) = engines(self.host, machine.name(), seat.asset, &others.iter().map(String::as_str).collect()).await?;
                let bundle = Bundle::new(self.document, &engines).await?;
                let prior = seat.services.machine.root().read(&seat.installation.document()).await?.and_then(|prior| zirbana::decoding::read::<Configuration>(&prior).ok());
                let member = prior.map(|prior| prior.member).filter(|id| fleet.member(&enrollment, machine).is_some_and(|member| member.id == *id)).unwrap_or_else(Uuid::new_v4);
                let configuration = Configuration { environment: self.name().clone(), member, bundle: bundle.clone(), settings };
                let installed = seat.install(&fleet, record, enrollment, &configuration, &engines).await;
                let enrollment = installed.map_err(during(format_args!("start the enrolled controller on {machine}. Repeat controller install to resume")))?;
                if enrollment.desired.as_ref().is_some_and(|update| update.bundle == bundle) {
                    return Ok(());
                }
                let obstacle = |member: &Member| {
                    let sealed = sealed.as_ref().filter(|_| member.settings.workspace.is_none()).map(|file| format!("its controller has no workspace for the sealed file `{file}`"));
                    missing.get(&member.asset).cloned().or(sealed)
                };
                let requested = enrollment.request(record, bundle, engines.iter().filter(|_| !others.is_empty()), obstacle).await;
                requested.map_err(during("ask the other controllers to follow. Repeat controller install to resume"))
            };
            let ((), untold) = claimed.change_controllers(&fleet, async |record, enrollment| self.run.bounded(async || installing(record, enrollment).await).await).await?;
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
            let missing = fleet.members(&enrollment).find(|(_, member)| member.settings.workspace.is_none()).map(|(machine, _)| machine.name());
            require_workspace(sealed_file(self).as_ref(), missing)?;
            let requesting = async || {
                let engines = self.host.engine.releases(self.name(), |asset| assets.contains(asset)).await?;
                let bundle = Bundle::new(self.document, &engines).await?;
                enrollment.clone().request(record, bundle, &engines, |_| None).await
            };
            self.run.bounded(requesting).await
        };
        fleet.change(self, requesting).await?;
        self.controllers().await
    }

    // --- [WITHDRAWAL]

    async fn withdraw_controllers(&self, fleet: &Fleet, leaving: &BTreeSet<Id<{ Kind::Machine }>>) -> Result<Vec<DeploymentError>, DeploymentError> {
        if leaving.is_empty() {
            return Ok(Vec::new());
        }
        let withdrawing = async |claimed: &Claimed<'_>| {
            let changing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
                let machines = enrollment.machines.into_iter().filter(|(machine, _)| !leaving.contains(machine)).collect();
                let left = Enrollment { machines, ..enrollment };
                let session = fleet.session(&left);
                let left = Enrollment { desired: left.desired.filter(|_| session.is_some()), ..left };
                Ok::<_, DeploymentError>(record.set(String::new(), Some(left).filter(|left| !left.machines.is_empty())).await?)
            };
            let ((), untold) = claimed.change_controllers(fleet, changing).await?;
            Ok(untold.into_iter().map(|error| error.during("withdraw the last controller. Repeat it once the monitor answers, or apply")).collect())
        };
        self.claimed(Scope::default().reading([environment_address()]), "withdraw controllers", withdrawing).await
    }

    pub async fn remove_controller(&self, machine: &Id<{ Kind::Machine }>) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let fleet = self.controller_fleet().await?;
        let untold = self.withdraw_controllers(&fleet, &BTreeSet::from([machine.clone()])).await?;
        let uninstalling = async || {
            let Seat { services, installation, .. } = Seat::reach(self, machine, &self.state().await?, None).await?;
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
        match self.controllers().await {
            Ok(status) => Ok((status, failure)),
            Err(unread) => both(failure.map_or(Ok(()), Err), Err(unread)).map(|((), status)| (status, None)),
        }
    }
}

impl Claimed<'_> {
    async fn change_controllers<T>(
        &self,
        fleet: &Fleet,
        change: impl AsyncFnOnce(&Claim<String, Enrollment>, Enrollment) -> Result<T, DeploymentError>,
    ) -> Result<(T, Vec<DeploymentError>), DeploymentError> {
        let changing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
            let former = fleet.session(&enrollment);
            let changed = change(record, enrollment).await;
            let session = record.state().get(&String::new()).and_then(|enrollment| fleet.session(enrollment));
            let current = async || {
                self.claim.require_current().await?;
                record.require_current().await
            };
            let untold = if session.is_some() && session == former { Vec::new() } else { self.monitors(&self.state()).tell_leadership(session, current).await };
            Ok::<_, DeploymentError>((changed?, untold))
        };
        fleet.change(self, changing).await
    }
}

// --- [REPLACED_SERVERS]

impl Controller {
    pub(super) async fn attend(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let fleet = &self.fleet;
        let enrollment = fleet.read().await?;
        let has_left = |machine: &Id<{ Kind::Machine }>| operator.require(machine).is_err() && state.declared.as_deref().is_some_and(|former| former.machines.find(machine).is_some());
        let server = |machine: &Id<{ Kind::Machine }>, member: &Member| if has_left(machine) { Server::Gone } else { member.server(machine, state) };
        let found = |wanted: Server| fleet.members(&enrollment).filter(|(machine, member)| server(machine, member) == wanted).map(|(machine, _)| machine.clone()).collect::<BTreeSet<_>>();
        let (gone, replaced) = (found(Server::Gone), found(Server::Replaced));
        let withdrawn = operator.withdraw_controllers(fleet, &gone).await.and_then(DeploymentError::all);
        let returning = stream::iter(&replaced).then(async |machine| operator.run.bounded(async || self.install_again(operator, machine, state).await).await.map_err(|error| error.at(machine)));
        let returned = returning.collect::<Vec<_>>().await;
        DeploymentError::collected(returned.into_iter().chain([withdrawn]))
    }

    async fn install_again(&self, operator: &Operator<'_>, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
        let fleet = &self.fleet;
        let seat = Seat::reach(operator, machine, state, None).await?;
        let is_there = state.hosts.get(machine) == Some(&seat.host_key);
        is_there.ok_or_else(|| DeploymentError::waiting(format_args!("an `apply` gives {machine} a new server, and the definition in force still leads to the former one")))?;
        let bundle = &self.configuration.bundle;
        let engines = operator.host.engine.releases(machine.name(), |asset| bundle.engines.contains_key(asset)).await?;
        let returning = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
            let Some(former) = fleet.member(&enrollment, machine).filter(|member| member.server(machine, state) == Server::Replaced).cloned() else { return Ok(()) };
            self.copy_files(&seat.services.machine, machine, &former.settings).await?;
            let configuration = Configuration { member: Uuid::new_v4(), settings: former.settings, ..self.configuration.clone() };
            seat.install(fleet, record, enrollment, &configuration, &engines).await?;
            tracing::info!(%machine, "installed the controller of a replaced machine again");
            Ok(())
        };
        fleet.change(operator, returning).await
    }

    async fn copy_files(&self, node: &Machine, machine: &Id<{ Kind::Machine }>, wanted: &Settings) -> Result<(), DeploymentError> {
        let own = &self.configuration.settings;
        let lacking =
            || DeploymentError::refused(machine.name(), "its controller had a credential file or workspace of which this controller has none to copy. Run `zirbana controller install` for it");
        let pairs = [(&own.credentials, &wanted.credentials), (&own.workspace, &wanted.workspace)];
        let pairs = pairs.into_iter().filter_map(|(own, wanted)| Some(own.clone().zip(Some(wanted.clone()?)).ok_or_else(lacking))).collect::<Result<Vec<_>, _>>()?;
        let reading = spawn_blocking(move || pairs.iter().map(|(source, destination)| placements(source, destination)).flatten_ok().collect::<io::Result<Vec<_>>>());
        Ok(node.root().place(reading.await.map_err(io::Error::from)??).await.map(drop)?)
    }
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
