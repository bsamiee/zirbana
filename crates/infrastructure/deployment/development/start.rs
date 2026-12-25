use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use futures::future::{OptionFuture, join_all};
use itertools::Either;
use nonempty_collections::nev;
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::sync::{OnceCell, SetOnce};
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::app::source::Source;
use zirbana::names::Name;
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_jobs::postgres::RelayGroup;
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::dependencies::Relation;
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_provisioning::execution::{Execution, Outputs, Step};
use zirbana_state::records::Fingerprint;

use super::{Lifetime, LocalEnvironment, Session, cleanup, guest, sessions};
use crate::application::configuration::{self, Configuration, inherited};
use crate::application::container::{Mode, gpu_request, process_name};
use crate::application::image::{Runnable, Sources, image};
use crate::application::process::{Launch, Launcher};
use crate::application::task::{Purpose, settle_interrupted};
use crate::application::{application, launching, retire, seeds, task};
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::install_local;
use crate::machines::daemons::{manager, supervise};
use crate::rollout::Outcome;
use crate::services::ports::{settle, start};
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::Claim;
use crate::worker::routes;
use crate::{DeploymentError, Exchange};

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: Docker,
    daemon: Daemon,
    observed: Observation,
    settled: Observation,
}

struct AppState<'run> {
    app: &'run App,
    image: OnceCell<Runnable>,
    launched: Mutex<Vec<Launch>>,
}

pub(super) struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    claim: &'run Claim,
    project: Project,
    inputs: SchemaInputs,
    refused: BTreeSet<Address>,
    unread: Mutex<Vec<(Address, DeploymentError)>>,
    processes: BTreeSet<String>,
    engine: OnceCell<Engine>,
    lease: SetOnce<tokio::sync::Mutex<Client<UnixStream>>>,
    sources: OnceCell<Sources>,
    apps: BTreeMap<&'run Name, AppState<'run>>,
    proxies: tokio::sync::Mutex<()>,
    files: Mutex<Vec<PathBuf>>,
    moved: Mutex<BTreeMap<(Name, NonZero<u16>), NonZero<u16>>>,
    relays: Mutex<Option<RelayGroup<String>>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Starting<'run> {
    pub(super) async fn new(environment: &'run LocalEnvironment<'run>, claim: &'run Claim) -> Result<Self, DeploymentError> {
        let (project, (inputs, mut unread)) = (environment.owned()?, environment.schemas().await);
        unread.extend(environment.resolved(&inputs).1);
        let (apps, named) = (&environment.document.apps, project.clone());
        let continuous = apps.iter().flat_map(|app| app.processes().filter(|(_, process)| !process.run.is_task()).map(move |(name, _)| (app.id.name(), name)));
        Ok(Self {
            environment,
            claim,
            project,
            inputs,
            refused: unread.iter().map(|(owner, _)| owner.clone()).collect(),
            unread: Mutex::new(unread),
            processes: continuous.map(|(app, name)| process_name(&named, app, name, None)).collect(),
            engine: OnceCell::new(),
            lease: SetOnce::new(),
            sources: OnceCell::new(),
            apps: apps.iter().map(|app| (app.id.name(), AppState { app, image: OnceCell::new(), launched: Mutex::default() })).collect(),
            proxies: tokio::sync::Mutex::default(),
            files: Mutex::default(),
            moved: Mutex::default(),
            relays: Mutex::default(),
        })
    }

    pub(super) async fn lost(&self) -> DeploymentError {
        let source = self.lease.wait().await.lock().await.closed().await;
        DeploymentError::Session { exchange: Exchange::Hold, source }
    }

    pub(super) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address.clone();
        let performed = match address.segments() {
            [Segment::Machine(_)] => step.bounded(Box::pin(install_local(self.environment.host, &self.environment.scopes()))).await?,
            [Segment::Machine(_), Segment::Runtime] => step.bounded(Box::pin(self.prepare())).await?,
            [Segment::Machine(_), Segment::Services] => step.bounded(Box::pin(self.serve(step))).await?,
            [Segment::Machine(_), Segment::Daemons] => step.bounded(self.supervise()).await?,
            [Segment::Machine(_), Segment::Release] => step.bounded(Box::pin(self.clean())).await?,
            [Segment::Machine(_), Segment::Daemon(_)] => step.bounded(self.relay()).await?,
            [Segment::Instance(_)] => step.bounded(Box::pin(self.contents(address, step))).await?,
            [Segment::App(name), Segment::Artifacts] => step.bounded(Box::pin(self.acquire(name))).await?,
            [Segment::App(app), Segment::Process(name)] => {
                let state = self.app(app)?;
                let process = state.app.processes().find(|(held, _)| *held == name).map(|(_, process)| process).ok_or_else(|| missing(name))?;
                if process.run.is_task() {
                    return Box::pin(self.run(step, state, name, process)).await;
                }
                step.bounded(Box::pin(self.launch(state, name))).await?
            }
            [Segment::App(name), Segment::Release] => step.bounded(self.retire(name)).await?,
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    pub(super) fn ended(self, Execution { completed, failed, withheld }: Execution<Address, DeploymentError>, ended: Option<DeploymentError>) -> Session {
        let Self { environment, claim, project, lease, apps, files, moved, relays, .. } = self;
        let record = claim.state().contents.record.clone();
        let is_running = |name: &Name| completed.contains_key(&record.address(name).child(Segment::Runtime));
        let ports = record.instances.iter().filter(|(name, _)| is_running(name)).map(|(name, held)| (name.clone(), held.ports.clone())).collect();
        let released = completed.keys().filter_map(|address| ProcessReference::try_from(address).ok()).filter_map(|reference| {
            let AppState { app, image, .. } = apps.get(reference.app.name())?;
            app.processes().find(|(name, process)| **name == reference.process && matches!(process.run, Trigger::Release))?;
            let name = process_name(&project, app.id.name(), &reference.process, None);
            Some(Launch::completed(reference, name, image.get()?.reference.digest.clone()))
        });
        let mut processes = released.collect::<Vec<_>>();
        processes.extend(apps.into_values().flat_map(|state| state.launched.into_inner().unwrap_or_else(PoisonError::into_inner)));
        Session {
            held: lease.into_inner().map(tokio::sync::Mutex::into_inner),
            relays: relays.into_inner().unwrap_or_else(PoisonError::into_inner),
            home: environment.host.home.clone(),
            files: files.into_inner().unwrap_or_else(PoisonError::into_inner),
            processes,
            ports,
            moved: moved.into_inner().unwrap_or_else(PoisonError::into_inner),
            record,
            outcome: Outcome::unfinished(failed, withheld, ended),
        }
    }

    fn app(&self, name: &Name) -> Result<&AppState<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| missing(name)) }

    fn engine(&self) -> Result<&Engine, DeploymentError> { self.engine.get().ok_or_else(|| missing(&"a local Docker engine")) }

    // --- [ENGINE]

    async fn prepare(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, project, lifetime, bound, .. } = self.environment;
        let (home, needs) = (EngineHome::User(&host.home), self.environment.needs_docker());
        guest::converge(document, host, needs, *bound).await?;
        let reached = if needs { Some(guest::docker(home).await?) } else { guest::observe(home).await? };
        let Some((docker, daemon)) = reached else { return Ok(()) };
        let (id, checkout) = (daemon.info.id.as_deref(), self.claim.state().contents.checkout.clone());
        checkout.as_ref().map_or(Ok(()), |checkout| checkout.require(id))?;
        if *lifetime != Lifetime::Kept {
            #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
            let label = LeaseKey::try_new(&project.name).expect("a project's text");
            drop(self.lease.set(tokio::sync::Mutex::new(sessions::held(&host.home, &host.engine, &label).await?)));
        }
        if *lifetime == Lifetime::Session && !document.apps.is_empty() {
            docker.recover_replacements(&self.project, |_| true).await?;
            docker.ensure_network(&project.namespace, self.project.network()).await?;
        }
        let bound_checkout = checkout.clone().map(|checkout| checkout.bound(&docker, id)).transpose()?.filter(|next| checkout.as_ref() != Some(next));
        if bound_checkout.is_some() {
            let binding = self.claim.update(|state| {
                state.contents.checkout = bound_checkout;
                Ok::<_, DeploymentError>(())
            });
            binding.await?;
        }
        let observed = docker.observe_project(project, *bound).await?;
        let settled = launching(observed.clone(), BTreeSet::new());
        drop(self.engine.set(Engine { docker, daemon, observed, settled }));
        Ok(())
    }

    async fn supervise(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { host, resources, project, bound, .. } = self.environment;
        supervise(&manager(Machine::Local, &host.home), &host.root, project, None, &resources.daemons, &|daemon| !self.environment.keeps(&self.claim.state(), &daemon.into()), *bound).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { project, bound, .. } = self.environment;
        let Some(Engine { docker, daemon, observed, .. }) = self.engine.get() else { return Ok(()) };
        let services = self.environment.resolved(&self.inputs).0;
        let unread = core::mem::take(&mut *self.unread.lock().unwrap_or_else(PoisonError::into_inner));
        unread.into_iter().for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let prepare = async |taken: &BTreeSet<NonZero<u16>>, owners: Option<&BTreeSet<Address>>| {
            let observed = match owners {
                None => observed.clone(),
                Some(_) => docker.observe_project(project, *bound).await?,
            };
            let (record, replaced, operations) =
                self.environment.operations(&services, (docker, daemon), self.environment.disposable(observed, &self.claim.state()), self.claim.state().contents.record.clone(), taken).await?;
            let drawn = services.names().filter(|name| owners.is_none_or(|owners| owners.contains(&services.address(name))));
            let drawn = drawn.filter_map(|name| Some((name.clone(), record.instances.get(name)?.clone()))).collect::<Vec<_>>();
            let drawing = |state: &mut crate::state::Snapshot| {
                state.contents.record.instances.extend(drawn);
                Ok::<_, DeploymentError>(())
            };
            self.claim.update(drawing).await?;
            let mut moved = self.moved.lock().unwrap_or_else(PoisonError::into_inner);
            replaced.into_iter().for_each(|(port, was)| _ = moved.entry(port).or_insert(was));
            Ok((record, operations))
        };
        start((docker, project), *bound, services.reserved_ports(), prepare, self.claim, step).await
    }

    async fn contents(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let instance = resources.instances.iter().find(|held| held.address() == *address).map(Instance::name).ok_or_else(|| missing(address))?;
        let services = self.environment.resolved(&self.inputs).0.contents(instance, |_| true);
        let _writing = OptionFuture::from(services.shares_a_proxy().then(|| self.proxies.lock())).await;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        let is_whole = resources.instances.iter().filter(|held| held.name() == instance).flat_map(|held| &held.shares).all(|share| !self.refused.contains(&share.owner));
        let record = self.claim.state().contents.record.clone();
        let failures = seeds::reconcile(&services, (&self.engine()?.docker, &record), (document, &resources.instances), None, is_whole, self.claim, settled).await?;
        DeploymentError::all(failures.into_iter().map(|(_, error)| error))
    }

    async fn identity(&self, (instance, share): (&Name, &Share)) -> Result<Value, DeploymentError> {
        let state = self.claim.state();
        let stored = state.contents.record.stored(instance)?.instance;
        let database = match share.kind {
            ShareKind::Database { .. } => Some(seeds::database_identity(&self.engine()?.docker, &self.environment.project, instance, share.object()).await?),
            _ => None,
        };
        Ok(serde_json::to_value((stored.shares.get(&share.native_name), stored.volume_created_at, database))?)
    }

    async fn relay(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, resources, project, bound, .. } = self.environment;
        let record = self.claim.state().contents.record.clone();
        let mut relay = routes(&resources.instances, &document.backend)?;
        relay.retain((&self.engine()?.docker, project), &record, *bound).await?;
        let started = relay.start(&record).await?;
        *self.relays.lock().unwrap_or_else(PoisonError::into_inner) = Some(started);
        Ok(())
    }

    // --- [APPS]

    async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, bound, .. } = self.environment;
        let (AppState { app, image: cell, .. }, Engine { docker, daemon, .. }) = (self.app(name)?, self.engine()?);
        let acquiring = async {
            let capture = match app.source {
                Source::Image(_) => None,
                Source::Base(_) | Source::Files(_) => {
                    let apps = document.apps.iter().collect::<Vec<_>>();
                    let sources = self.sources.get_or_try_init(async || Sources::open(host, &apps, *bound).await).await?;
                    let written = sources.write(app).await?;
                    self.files.lock().unwrap_or_else(PoisonError::into_inner).extend(written);
                    Some(sources.capture(&self.project, app, &nev![(docker, &daemon.platform)]).await?)
                }
            };
            image((docker, daemon), host, (&document.backend, app), capture, *bound).await
        };
        let (acquired, settled) = tokio::join!(Box::pin(acquiring), settle_interrupted(docker, self.claim, Some(name), false));
        let (image, ()) = both(acquired, settled)?;
        drop(cell.set(image));
        Ok(())
    }

    fn configured<'state>(&self, AppState { app, image, .. }: &'state AppState<'_>) -> Result<(&'state Runnable, Configuration), DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let image = image.get().ok_or_else(|| missing(&app.id))?;
        Ok((image, configuration::local((document, &self.project), app, &resources.instances, &self.claim.state().contents.record)?))
    }

    async fn launch(&self, state: &AppState<'_>, name: &Name) -> Result<(), DeploymentError> {
        let (Engine { docker, daemon, settled, .. }, (image, configuration)) = (self.engine()?, self.configured(state)?);
        let (launched, failed) =
            Launcher { docker, observed: settled, desired: &self.processes }.replicas((&self.project, daemon), (state.app, name, &[None], Mode::Session), (image, &configuration)).await?;
        state.launched.lock().unwrap_or_else(PoisonError::into_inner).extend(launched);
        DeploymentError::all(failed)
    }

    async fn run(&self, step: &mut Step<'_, Address, DeploymentError>, state: &AppState<'_>, name: &Name, process: &Process) -> Result<Outputs, DeploymentError> {
        let (Engine { docker, daemon, .. }, app, instances) = (self.engine()?, state.app, &self.environment.resources.instances);
        let record = self.claim.state().contents.record.clone();
        let due = match &process.run {
            Trigger::Continuous => return Ok(Outputs::default()),
            Trigger::Release => task::released(docker, (self.purpose(state, process).await?, None), step).await?,
            Trigger::Seed(key) => seeds::attempt((docker, &self.project), app, (name, key), (instances, &record), step).await?,
        };
        let attempt = match due {
            Either::Left(outputs) => return Ok(outputs),
            Either::Right(attempt) => attempt,
        };
        let device = process.gpus.map(gpu_request);
        Box::pin(task::run((docker, daemon, &self.project), app, (name, process), async { self.configured(state) }, device.as_ref(), (attempt, step))).await
    }

    async fn purpose(&self, state @ AppState { app, .. }: &AppState<'_>, process: &Process) -> Result<Purpose, DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let (image, _) = self.configured(state)?;
        let settings = inherited(app).ok().map(|settings| settings.into_iter().map(|(name, value)| (name.to_string(), OsString::into_encoded_bytes(value))).collect::<BTreeMap<_, _>>());
        let (dependencies, owner) = (resources.dependencies(document), Address::from(&app.id));
        let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == owner).map(|link| &link.to).collect::<BTreeSet<_>>();
        let shares = resources.instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), share)));
        let identities = join_all(shares.filter(|(_, share)| needed.contains(&share.owner)).map(|held| self.identity(held))).await;
        let identities = identities.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(Purpose::Release(Fingerprint::of(&(process, settings, &image.reference.digest, identities))?))
    }

    async fn retire(&self, app: &Name) -> Result<(), DeploymentError> {
        let docker = &self.engine()?.docker;
        let listed = docker.project_containers(&self.project).await?;
        let state = self.app(app)?;
        let launched = core::mem::take(&mut *state.launched.lock().unwrap_or_else(PoisonError::into_inner));
        let kept = launched.iter().collect::<Vec<_>>();
        let retired =
            retire(docker, &self.project, &kept, listed.iter().filter(|held| application(held).is_some_and(|held| state.app.names().any(|name| *name == held))), false, self.environment.bound).await;
        *state.launched.lock().unwrap_or_else(PoisonError::into_inner) = launched;
        retired
    }

    async fn clean(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { host, lifetime, bound, .. } = self.environment;
        if *lifetime == Lifetime::Kept {
            cleanup::collect_if_due(&host.home).await;
            return Ok(());
        }
        let docker = &self.engine()?.docker;
        let listed = docker.project_containers(&self.project).await?;
        let is_undeclared = |app: Name| !self.apps.contains_key(&app);
        retire(docker, &self.project, &[], listed.iter().filter(|held| application(held).is_some_and(is_undeclared)), false, *bound).await
    }
}

fn missing(subject: &(impl ToString + ?Sized)) -> DeploymentError { DockerError::Missing { subject: subject.to_string() }.into() }
