use core::{convert, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use tokio::task::spawn_blocking;
use uuid::Uuid;
use walkdir::WalkDir;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana::secrets::{Resolved, Source};
use zirbana_machine::Machine;
use zirbana_machine::files::{self, Content, Placement};
use zirbana_service_manager::ServiceManager;
use zirbana_service_manager::supervision::Limits;
use zirbana_state::{Claim, Scope, StateFailure};

use super::installation::{Configuration, Installation};
use super::{Controller, Install, Status, operating};
use crate::DeploymentError;
use crate::definition::{Definition, target};
use crate::errors::unsupported_by;
use crate::host::engine::{Platform, Release};
use crate::host::{Host, Run};
use crate::machines::bootstrap::Destination;
use crate::machines::daemons::manager;
use crate::observation::monitoring::tell_leadership;
use crate::operator::Operator;
use crate::state::controllers::{Artifact, Bundle, Enrollment, Fleet, Member, Server, Settings, Update};
use crate::state::{Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

struct Seat<'run> {
    machine: &'run Id<{ Kind::Machine }>,
    services: ServiceManager,
    asset: &'static str,
    host_key: String,
}

impl<'run> Seat<'run> {
    async fn reach(operator: &Operator<'_>, machine: &'run Id<{ Kind::Machine }>, state: &Snapshot, claim: Option<&crate::state::Claim>) -> Result<Self, DeploymentError> {
        let named = operator.environment.ok_or_else(|| unsupported_by(machine.name(), "controller installation needs a named environment"))?;
        let (declared, connections) = (target::machine(named, machine)?, operator.connections(named));
        let client = connections.client(declared, state).await?;
        let host_key = match claim {
            Some(claim) => connections.enroll(claim, declared, state, &client).await?,
            None => client.host_key().to_string(),
        };
        let reached = Machine::from(client);
        let Destination { home, architecture } = Destination::read(&reached, machine.name()).await?;
        let Platform { asset, .. } = Platform::linux(machine.name(), &architecture)?;
        Ok(Self { machine, services: manager(reached, &home), asset, host_key })
    }

    async fn enrolled(&self, fleet: &Fleet, enrollment: Enrollment, id: Uuid, settings: Settings) -> Result<Enrollment, DeploymentError> {
        let location = fleet.location.ok_or_else(|| StateFailure::conflict(&fleet.main, "lost its state during controller installation"))?;
        let member = Member { id, location, since: fleet.main.time().await?, host_key: self.host_key.clone(), asset: self.asset.to_owned(), settings, obstacle: None };
        let session = fleet.session(&enrollment);
        let machines = enrollment.machines.into_iter().chain([(self.machine.clone(), member)]).collect();
        Ok(Enrollment { session: session.map_or_else(Uuid::new_v4, |session| session.id), machines, desired: enrollment.desired.filter(|_| session.is_some()) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn absolute(path: PathBuf) -> Result<PathBuf, DeploymentError> {
    let is_absolute = path.is_absolute() && path.to_str().is_some();
    is_absolute.ok_or_else(|| DeploymentError::Destination { name: path.display().to_string(), reason: "state an absolute UTF-8 path on the controller machine".to_owned() })?;
    Ok(path)
}

fn sealed_file(document: &Document, environment: &Name) -> Result<Option<String>, DeploymentError> {
    let Resolved { application, suppliers, state, exchange } = document.secret_sources(Some(target::environment(document, environment)?));
    let sealed = [application, suppliers, state, exchange].into_iter().find_map(|source| match source {
        Source::Sealed { file, .. } => Some(file.display().to_string()),
        _ => None,
    });
    Ok(sealed)
}

fn require_workspace(sealed: Option<&String>, missing: Option<&Name>) -> Result<(), DeploymentError> {
    missing.zip(sealed).map_or(Ok(()), |(machine, file)| Err(unsupported_by(machine, format!("install with a controller workspace holding the sealed file `{file}`"))))
}

impl Fleet {
    async fn change<T>(&self, run: &Run, host: &Host, change: impl AsyncFnOnce(&Claim<String, Enrollment>, Enrollment) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let claim = self.enrollment.claim_until::<String, Enrollment>(Scope::everything(), &host.claimant("manage controllers"), run.interrupted()).await?;
        let enrollment = claim.found().get(&String::new()).cloned().unwrap_or_default();
        let changing = async {
            let changed = change(&claim, enrollment).await?;
            self.prune(&claim).await?;
            Ok(changed)
        };
        DeploymentError::cleaned(changing.await, claim.release().await.map_err(DeploymentError::from))
    }
}

// --- [REQUESTS]

impl Bundle {
    async fn new(definition: &Definition, engines: &BTreeMap<String, Release>) -> Result<Self, DeploymentError> {
        let artifacts = stream::iter(engines).then(async |(asset, release)| Ok::<_, DeploymentError>((asset.clone(), Artifact { version: release.version.clone(), sha256: release.sha256().await? })));
        Ok(Self { document: definition.value()?, engines: artifacts.try_collect().await? })
    }
}

impl Enrollment {
    async fn requesting(
        self,
        record: &Claim<String, Self>,
        bundle: Bundle,
        engines: impl IntoIterator<Item = (&String, &Release)>,
        obstacle: impl Fn(&Member) -> Option<String>,
    ) -> Result<Self, DeploymentError> {
        let saving = stream::iter(engines).then(async |(asset, release)| {
            let stored = self.desired.as_ref().and_then(|update| Some((update.bundle.engines.get(asset)?, update.blobs.get(asset)?)));
            let blob = match stored.filter(|(engine, _)| bundle.engines.get(asset).is_some_and(|wanted| wanted.sha256 == engine.sha256)) {
                Some((_, blob)) => blob.clone(),
                None => record.attachments(&String::new()).save(release.read().await?).await?,
            };
            Ok::<_, DeploymentError>((asset.clone(), blob))
        });
        let blobs = saving.try_collect().await?;
        let machines = self.machines.into_iter().map(|(machine, member)| (machine, Member { obstacle: obstacle(&member), ..member })).collect();
        Ok(Self { machines, desired: Some(Update { bundle, blobs }), ..self })
    }
}

async fn engines(host: &Host, machine: &Name, own: &str, others: &BTreeSet<&str>) -> Result<(BTreeMap<String, Release>, BTreeMap<String, String>), DeploymentError> {
    let engines = host.engine.releases(machine, |asset| asset == own).await?;
    let absent = others.iter().filter(|other| !engines.contains_key(**other));
    let asked = join_all(absent.map(async |other| (*other, host.engine.releases(machine, |asset| asset == *other).await))).await;
    let answers = asked.into_iter().map(|(other, found)| match found {
        Ok(found) => Ok(Either::Left(found)),
        Err(error) if error.class().is_transient() => Err(error),
        Err(DeploymentError::Unsupported { reason, .. }) => Ok(Either::Right((other.to_owned(), reason))),
        Err(error) => Ok(Either::Right((other.to_owned(), Report::new(&error).to_string()))),
    });
    let (found, missing): (Vec<_>, BTreeMap<_, _>) = answers.collect::<Result<Vec<_>, _>>()?.into_iter().partition_map(convert::identity);
    Ok((iter::chain(engines, found.into_iter().flatten()).collect(), missing))
}

// --- [ENROLLMENT]

pub async fn install(run: &Run, definition: &Definition, host: &Host, request: Install) -> Result<Status, DeploymentError> {
    let Install { environment, machine, credentials, workspace, memory, cpus, files } = request;
    let scope = Scope::write([Address::from(&machine)]).reading([environment_address()]);
    let limits = Limits { memory: memory.map(|size| size.0), cpus, files };
    let settings = Settings { credentials: credentials.map(absolute).transpose()?, workspace: workspace.map(absolute).transpose()?, limits };
    let (document, machine) = (definition.document(), &machine);
    let operator = operating(run, document, &environment, host)?;
    let sealed = sealed_file(document, &environment)?;
    require_workspace(sealed.as_ref(), settings.workspace.is_none().then_some(machine.name()))?;
    operator
        .claimed(run, scope, "install controller", async |claim| {
            let installation = &Installation::new(document, &environment);
            let fleet = Fleet::of(&operator).await?;
            let seat = run.bounded(async || Seat::reach(&operator, machine, &claim.state(), Some(claim)).await).await?;
            let installing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
                let others = fleet.members(&enrollment).filter(|(enrolled, _)| *enrolled != machine).map(|(_, member)| member.asset.clone()).collect::<BTreeSet<_>>();
                let (engines, missing) = engines(host, machine.name(), seat.asset, &others.iter().map(String::as_str).collect()).await?;
                let bundle = Bundle::new(definition, &engines).await?;
                let prior = seat.services.machine.root().read(&installation.document()).await?.and_then(|prior| zirbana::decoding::read::<Configuration>(&prior).ok());
                let id = prior.map(|prior| prior.member).filter(|id| fleet.member(&enrollment, machine).is_some_and(|member| member.id == *id)).unwrap_or_else(Uuid::new_v4);
                let is_first = fleet.session(&enrollment).is_none();
                let enrollment = seat.enrolled(&fleet, enrollment, id, settings.clone()).await?;
                let configuration = Configuration { environment: environment.clone(), member: id, bundle: bundle.clone(), settings };
                let enroll = async || {
                    record.set(String::new(), Some(enrollment.clone())).await?;
                    if is_first {
                        let untold = tell_leadership(&operator, &claim.state(), fleet.session(&enrollment), async || {
                            claim.require_current().await?;
                            record.require_current().await
                        })
                        .await;
                        untold.into_iter().for_each(|failure| tracing::warn!(error = %Report::new(failure), "the leader tells it once it answers"));
                    }
                    Ok::<_, DeploymentError>(())
                };
                let started = installation.start(run, &seat.services, (&configuration, seat.asset, fleet.main.lease), &engines, enroll).await;
                started.map_err(|error| error.during(format!("start the enrolled controller on {machine}. Repeat controller install to resume")))?;
                let is_requested = enrollment.desired.as_ref().is_some_and(|update| update.bundle == bundle);
                let obstacle = |member: &Member| {
                    let sealed = sealed.as_ref().filter(|_| member.settings.workspace.is_none()).map(|file| format!("its controller has no workspace for the sealed file `{file}`"));
                    missing.get(&member.asset).cloned().or(sealed)
                };
                let requesting = (!is_requested).then(async || {
                    let stored = engines.iter().filter(|_| !others.is_empty());
                    let requested = enrollment.requesting(record, bundle, stored, obstacle).await?;
                    Ok::<_, DeploymentError>(record.set(String::new(), Some(requested)).await?)
                });
                let requested = OptionFuture::from(requesting).await.transpose().map(drop);
                requested.map_err(|error| error.during("ask the other controllers to follow. Repeat controller install to resume"))
            };
            fleet.change(run, host, async |record, enrollment| run.bounded(async || installing(record, enrollment).await).await).await?;
            run.bounded(async || fleet.status(&operator).await).await
        })
        .await
}

// --- [UPDATES]

pub async fn update(run: &Run, definition: &Definition, environment: &Name, host: &Host) -> Result<Status, DeploymentError> {
    let operator = operating(run, definition.document(), environment, host)?;
    let fleet = run.bounded(async || Fleet::of(&operator).await).await?;
    let requesting = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
        let assets = fleet.members(&enrollment).map(|(_, member)| member.asset.as_str()).collect::<BTreeSet<_>>();
        (!assets.is_empty()).ok_or_else(|| unsupported_by(environment, "install a controller before requesting an engine update"))?;
        let missing = fleet.members(&enrollment).find(|(_, member)| member.settings.workspace.is_none()).map(|(machine, _)| machine.name());
        require_workspace(sealed_file(definition.document(), environment)?.as_ref(), missing)?;
        let requesting = async || {
            let engines = host.engine.releases(environment, |asset| assets.contains(asset)).await?;
            let bundle = Bundle::new(definition, &engines).await?;
            enrollment.clone().requesting(record, bundle, &engines, |_| None).await
        };
        Ok(record.set(String::new(), Some(run.bounded(requesting).await?)).await?)
    };
    fleet.change(run, host, requesting).await?;
    run.bounded(async || fleet.status(&operator).await).await
}

// --- [WITHDRAWAL]

async fn withdraw(run: &Run, operator: &Operator<'_>, fleet: &Fleet, leaving: &BTreeSet<Id<{ Kind::Machine }>>) -> Result<Vec<DeploymentError>, DeploymentError> {
    let withdrawing = async |claim: &crate::state::Claim| {
        let changing = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
            let machines = enrollment.machines.into_iter().filter(|(machine, _)| !leaving.contains(machine)).collect();
            let left = Enrollment { machines, ..enrollment };
            let is_led = fleet.session(&left).is_some();
            let left = Enrollment { desired: left.desired.filter(|_| is_led), ..left };
            record.set(String::new(), Some(left).filter(|left| !left.machines.is_empty())).await?;
            let current = async || {
                claim.require_current().await?;
                record.require_current().await
            };
            let telling = (!is_led).then(async || tell_leadership(operator, &claim.state(), None, current).await);
            let untold = OptionFuture::from(telling).await.unwrap_or_default();
            Ok::<_, DeploymentError>(untold.into_iter().map(|error| error.during("withdraw the last controller. Repeat it once the monitor answers, or apply")).collect())
        };
        fleet.change(run, operator.host, changing).await
    };
    operator.claimed(run, Scope::default().reading([environment_address()]), "withdraw controllers", withdrawing).await
}

pub async fn remove(run: &Run, document: &Document, environment: &Name, machine: &Id<{ Kind::Machine }>, host: &Host) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
    let operator = operating(run, document, environment, host)?;
    let installation = Installation::new(document, environment);
    let fleet = run.bounded(async || Fleet::of(&operator).await).await?;
    let untold = withdraw(run, &operator, &fleet, &BTreeSet::from([machine.clone()])).await?;
    let uninstalled = run
        .bounded(async || {
            let Seat { services, .. } = Seat::reach(&operator, machine, &operator.state().await?, None).await?;
            let uninstalling = async {
                let is_reinstalled = fleet.read().await?.machines.contains_key(machine);
                (!is_reinstalled).ok_or_else(|| unsupported_by(machine.name(), "a new controller installation replaced the removed one"))?;
                services.reconcile(&installation.name, &[], |_| true, run.parallel).await?;
                Ok(services.machine.root().place([(installation.root.as_path(), Content::Absent)]).await.map(drop)?)
            };
            services.machine.root().while_locked(&installation.lock, uninstalling, DeploymentError::from).await
        })
        .await;
    let failure = DeploymentError::all(untold.into_iter().chain(uninstalled.err())).err();
    match (run.bounded(async || fleet.status(&operator).await).await, failure) {
        (Ok(status), failure) => Ok((status, failure)),
        (Err(unread), Some(error)) => Err(error.cleanup(unread)),
        (Err(unread), None) => Err(unread),
    }
}

// --- [REPLACED_SERVERS]

impl Controller {
    pub(super) async fn attend(&self, run: &Run, document: &Document, host: &Host, state: &Snapshot) -> Result<(), DeploymentError> {
        let operator = operating(run, document, &self.configuration.environment, host)?;
        let fleet = self.connection.current();
        let enrollment = fleet.read().await?;
        let named = target::environment(document, &self.configuration.environment)?;
        let has_left = |machine: &Id<{ Kind::Machine }>| target::machine(named, machine).is_err() && state.declared.as_deref().is_some_and(|former| target::machine(former, machine).is_ok());
        let server = |machine: &Id<{ Kind::Machine }>, member: &Member| if has_left(machine) { Server::Gone } else { member.server(machine, state) };
        let found = |wanted: Server| fleet.members(&enrollment).filter(|(machine, member)| server(machine, member) == wanted).map(|(machine, _)| machine.clone()).collect::<BTreeSet<_>>();
        let (gone, replaced) = (found(Server::Gone), found(Server::Replaced));
        let withdrawing = (!gone.is_empty()).then(async || DeploymentError::all(withdraw(run, &operator, &fleet, &gone).await?));
        let withdrawn = OptionFuture::from(withdrawing).await.unwrap_or(Ok(()));
        let returning = stream::iter(&replaced).then(async |machine| run.bounded(async || self.install_again(run, &operator, machine, state).await).await.map_err(|error| error.at(machine)));
        let returned = returning.collect::<Vec<_>>().await;
        DeploymentError::collected(returned.into_iter().chain([withdrawn])).map(drop)
    }

    async fn install_again(&self, run: &Run, operator: &Operator<'_>, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
        let fleet = self.connection.current();
        let seat = Seat::reach(operator, machine, state, None).await?;
        let bundle = &self.configuration.bundle;
        let engines = operator.host.engine.releases(machine.name(), |asset| bundle.engines.contains_key(asset)).await?;
        let returning = async |record: &Claim<String, Enrollment>, enrollment: Enrollment| {
            let Some(former) = fleet.member(&enrollment, machine).filter(|member| member.server(machine, state) == Server::Replaced).cloned() else { return Ok(()) };
            self.copy_files(&seat.services.machine, machine, &former.settings).await?;
            let id = Uuid::new_v4();
            let configuration = Configuration { member: id, settings: former.settings.clone(), ..self.configuration.clone() };
            let enrollment = seat.enrolled(&fleet, enrollment, id, former.settings).await?;
            let enroll = async || Ok::<_, DeploymentError>(record.set(String::new(), Some(enrollment)).await?);
            self.installation.start(run, &seat.services, (&configuration, seat.asset, fleet.main.lease), &engines, enroll).await?;
            tracing::info!(%machine, "installed the controller of a replaced machine again");
            Ok(())
        };
        fleet.change(run, operator.host, returning).await
    }

    async fn copy_files(&self, node: &Machine, machine: &Id<{ Kind::Machine }>, wanted: &Settings) -> Result<(), DeploymentError> {
        let own = &self.configuration.settings;
        let lacking = || unsupported_by(machine.name(), "its controller had a credential file or workspace of which this controller has none to copy. Run `zirbana controller install` for it");
        let pairs = [(&own.credentials, &wanted.credentials), (&own.workspace, &wanted.workspace)];
        let pairs = pairs.into_iter().filter_map(|(own, wanted)| Some(own.clone().zip(Some(wanted.clone()?)).ok_or_else(lacking))).collect::<Result<Vec<_>, _>>()?;
        let reading = spawn_blocking(move || pairs.iter().map(|(source, destination)| placements(source, destination)).flatten_ok().collect::<io::Result<Vec<_>>>());
        Ok(node.root().place(reading.await.map_err(io::Error::from)??).await.map(drop)?)
    }
}

fn placements(source: &Path, destination: &Path) -> io::Result<Vec<Placement>> {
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
        Ok::<_, io::Error>(Placement { path, content })
    });
    placements.collect()
}
