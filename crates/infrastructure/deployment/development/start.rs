use core::num::NonZero;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerSummary, Network};
use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::nev;
use oci_spec::image::Digest;
use secrecy::ExposeSecret;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::app::source::Source;
use zirbana::names::Name;
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, DockerError, Owner, Project};
use zirbana_placement::services::Instance;
use zirbana_provisioning::execution::{Execution, Outputs, Step};

use super::{Lifetime, LocalEnvironment, Session, cleanup, durable, guest};
use crate::DeploymentError;
use crate::application::configuration::{self, Configuration};
use crate::application::container::{Mode, Workload, gpu_request, process_name};
use crate::application::image::{Runnable, Sources, discard_unneeded, image};
use crate::application::process::Launch;
use crate::application::task::{Purpose, Task, data_identity, data_shares, settle_interrupted};
use crate::application::{AppHost, application, launching};
use crate::containers::{self, ContainerHost};
use crate::disclosure::Kept;
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::install_local;
use crate::machines::daemons::{supervise, supervise_bound};
use crate::record::stamp;
use crate::rollout::Outcome;
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{settle, start, unmounted};
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::{Claim, sealed};
use crate::values::{LocalValues, Values, daemon_deferred, deferred};
use crate::worker::{Relays, awaited};

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: Docker,
    daemon: Daemon,
    observed: Observation,
    settled: Observation,
}

struct Acquired {
    image: Runnable,
    source: Digest,
}

struct LocalApp<'run> {
    app: &'run App,
    acquired: OnceCell<Acquired> = OnceCell::const_new(),
}

impl LocalApp<'_> {
    fn acquired(&self) -> Result<&Acquired, DeploymentError> { self.acquired.get().ok_or_else(|| missing(&self.app.id)) }
}

pub(super) struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    claim: &'run Claim,
    reached: OnceCell<Option<(Docker, Daemon)>>,
    project: Project,
    inputs: SchemaInputs,
    services: Services<'run>,
    unread: Mutex<Vec<(Address, DeploymentError)>>,
    engine: OnceCell<Engine>,
    sources: OnceCell<Sources>,
    apps: BTreeMap<&'run Name, LocalApp<'run>>,
    processes: BTreeSet<String>,
    proxies: tokio::sync::Mutex<()>,
    session: Mutex<Session>,
}

impl<'run> Starting<'run> {
    pub(super) fn new(
        environment: &'run LocalEnvironment<'run>,
        claim: &'run Claim,
        reached: Option<(Docker, Daemon, Owner)>,
        (inputs, uncaptured): (SchemaInputs, Vec<(Address, DeploymentError)>),
    ) -> Self {
        let (reached, owner) = reached.map(|(docker, daemon, owner)| ((docker, daemon), owner)).unzip();
        let (project, apps) = (Project { owner, ..environment.project.clone() }, environment.apps());
        let (services, unresolved) = environment.resolved(&inputs);
        let continuous = apps.iter().flat_map(|app| app.processes().filter(|(_, process)| !process.run.is_task()).map(move |(name, _)| (app.id.name(), name)));
        let processes = continuous.map(|(app, name)| process_name(&project, app, name, None)).collect();
        Self {
            environment,
            claim,
            reached: OnceCell::new_with(reached.map(Some)),
            project,
            inputs,
            services,
            unread: Mutex::new(uncaptured.into_iter().chain(unresolved).collect()),
            engine: OnceCell::new(),
            sources: OnceCell::new(),
            apps: apps.iter().map(|app| (app.id.name(), LocalApp { app, .. })).collect(),
            processes,
            proxies: tokio::sync::Mutex::default(),
            session: Mutex::default(),
        }
    }

    pub(super) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        let performed = match address.segments() {
            [Segment::Machine(_)] => step.bounded(Box::pin(install_local(self.environment.host, &self.environment.scopes()))).await?,
            [Segment::Machine(_), Segment::Runtime] => step.bounded(Box::pin(self.prepare())).await?,
            [Segment::Machine(_), Segment::Services] => step.bounded(Box::pin(self.serve(step))).await?,
            [Segment::Container(name)] if self.environment.resources.containers.iter().any(|container| container.id.name() == name && deferred(container.env.values())) => {
                return step.bounded(Box::pin(self.bound_container(address, name))).await?;
            }
            [Segment::Volume(name)] => {
                let volume = self.environment.resources.volumes.iter().find(|volume| volume.id.name() == name).ok_or_else(|| missing(name))?;
                let engine = self.engine()?;
                let host = crate::volumes::Host::Local(&self.environment.host.home);
                step.bounded(Box::pin(crate::volumes::ensure(self.claim, &self.environment.project, &engine.docker, &engine.observed, volume, host))).await?
            }
            [Segment::Machine(_), Segment::Daemons] => step.bounded(self.supervise(step)).await?,
            [Segment::Daemon(name)] if self.environment.resources.daemons.iter().any(|daemon| daemon.id.name() == name && daemon_deferred(daemon)) => {
                return step.bounded(Box::pin(self.bound_daemon(name, address))).await?;
            }
            [Segment::Machine(_), Segment::Release] => step.bounded(Box::pin(self.clean())).await?,
            [Segment::Machine(_), Segment::Daemon(_)] => step.bounded(self.relay()).await?,
            [Segment::Instance(_)] => step.bounded(Box::pin(self.contents(address, step))).await?,
            [Segment::App(name), Segment::Artifacts] => step.bounded(Box::pin(self.acquire(name))).await?,
            [Segment::App(name), Segment::Process(process)] => {
                let held = self.app(name)?;
                let declared = held.app.process(process).ok_or_else(|| missing(process))?;
                match &declared.run {
                    Trigger::Continuous => step.bounded(Box::pin(self.launch(held, process, declared))).await?,
                    Trigger::Release | Trigger::Seed(_) => return Box::pin(self.run(step, held, process, declared)).await,
                    Trigger::Schedule(_) | Trigger::Manual => return step.bounded(async { self.register_process(held, process, declared) }).await?,
                }
            }
            [Segment::App(name), Segment::Release] => {
                let LocalApp { app, .. } = self.app(name)?;
                step.bounded(self.retire(|owner| app.names().any(|known| known == owner))).await?
            }
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    pub(super) async fn finish(&self) {
        let Some(Some((docker, _))) = self.reached.get() else { return };
        docker.finished().await;
    }

    pub(super) async fn ended(self, Execution { completed, failed, withheld }: Execution<Address, DeploymentError>, ended: Option<DeploymentError>) -> Session {
        _ = OptionFuture::from(self.reached.get().and_then(Option::as_ref).map(|(docker, _)| docker.shutdown())).await;
        let (session, record) = (self.session.into_inner(), self.claim.state().services.clone());
        let is_running = |name: &Name| completed.contains_key(&record.address(name).child(Segment::Runtime));
        let ports = record.instances.iter().filter(|(name, _)| is_running(name)).map(|(name, held)| (name.clone(), held.ports.clone())).collect();
        let released = completed.keys().filter_map(|address| ProcessReference::try_from(address).ok()).filter_map(|reference| {
            let LocalApp { app, acquired } = self.apps.get(reference.app.name())?;
            app.process(&reference.process).filter(|process| matches!(process.run, Trigger::Release))?;
            let name = process_name(&self.project, app.id.name(), &reference.process, None);
            Some(Launch::completed(reference, name, acquired.get()?.image.reference.digest.clone()))
        });
        let launched = session.processes.into_iter().sorted_by(|left, right| left.reference.cmp(&right.reference));
        Session {
            checkout: Some((self.environment.document.backend.clone(), self.environment.host.root.clone())),
            processes: released.chain(launched).collect(),
            ports,
            schemas: Kept(self.inputs.folders()),
            record: Kept(record),
            outcome: Outcome::unfinished(failed, withheld, ended),
            ..session
        }
    }

    fn app(&self, name: &Name) -> Result<&LocalApp<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| missing(name)) }

    fn engine(&self) -> Result<&Engine, DeploymentError> { self.engine.get().ok_or_else(|| missing(&"a local Docker engine")) }

    fn host(&self) -> Result<AppHost<'_>, DeploymentError> {
        let Engine { docker, daemon, settled, .. } = self.engine()?;
        Ok(AppHost { docker, daemon, project: &self.project, observed: settled, document: self.environment.document, environment: None, bound: self.environment.bound, claim: self.claim })
    }

    // --- [ENGINE]

    async fn prepare(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { host, project, resources, lifetime, bound, .. } = self.environment;
        let reached = self
            .reached
            .get_or_try_init(async || {
                if self.environment.needs_docker() {
                    return self.environment.reach().await.map(Some);
                }
                guest::observe(EngineHome::User(&host.home)).await.map(|(client, _)| client)
            })
            .await?;
        let Some((docker, daemon)) = reached.clone() else { return Ok(()) };
        let docker = self.claim.fenced(docker);
        let checkout = self.claim.state().checkout.clone().map(|checkout| checkout.bound(&docker, daemon.info.id.as_deref())).transpose()?;
        let binding = self.claim.update(|state| {
            state.checkout = checkout;
            Ok::<_, DeploymentError>(())
        });
        binding.await?;
        let runs_apps = !self.apps.is_empty();
        let observed = docker.observe_project(project, *bound).await?;
        let recovering = (runs_apps && !observed.replacing(project).is_empty()).then(async || {
            docker.recover_replacements(&self.project, |_| true).await?;
            Ok::<_, DeploymentError>(docker.observe_project(project, *bound).await?)
        });
        let observed = OptionFuture::from(recovering).await.transpose()?.unwrap_or(observed);
        let network = match resources.containers.as_slice() {
            [] if durable(&observed).next().is_none() => &self.project,
            _ => project,
        }
        .network();
        let is_absent = runs_apps && observed.networks.iter().all(|held| held.name.as_ref() != Some(&network.name));
        let created = OptionFuture::from(is_absent.then(|| docker.ensure_network(&project.namespace, network.clone()))).await.transpose()?;
        let joined = created.map(|id| Network { id: Some(id), name: Some(network.name), labels: network.labels, ..Network::default() });
        let observed = Observation { networks: observed.networks.into_iter().chain(joined).collect(), ..observed };
        let forgetting = self.claim.update(|state| Ok::<_, DeploymentError>(state.forget_gone(&observed, |_| true)));
        forgetting.await?.into_iter().for_each(|volume| tracing::warn!(volume, "the volume is gone with its data, so what kept it there starts empty"));
        let settled = launching(observed.clone(), BTreeSet::new());
        drop(self.engine.set(Engine { docker, daemon, observed, settled }));
        let is_leaving = |owner: &Name| self.apps.values().all(|held| held.app.names().all(|known| known != owner));
        OptionFuture::from((*lifetime == Lifetime::Session).then(|| self.retire(is_leaving))).await.transpose().map(drop)
    }

    async fn supervise(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let (manager, prefix, wanted, unfilled) = self.environment.daemons()?;
        let blocked = unfilled.iter().map(|(owner, _)| owner.clone()).collect::<BTreeSet<_>>();
        let deferred = self.environment.resources.daemons.iter().filter(|daemon| daemon_deferred(daemon)).map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        unfilled.into_iter().for_each(|(owner, error)| step.settle_part(&owner, Err(error)));
        let is_included =
            |daemon: &zirbana::reference::Id<{ zirbana::reference::Kind::Daemon }>| !deferred.contains(&daemon) && !blocked.contains(&daemon.into()) && !self.environment.keeps(&state, &daemon.into());
        supervise(&manager, &prefix, None, &wanted, &is_included, self.environment.bound).await?;
        self.environment.resources.daemons.iter().zip(&wanted).filter(|(daemon, _)| is_included(&daemon.id)).for_each(|(daemon, service)| {
            let address = Address::from(&daemon.id);
            let previous = state.record(&address).and_then(|held| held.outputs());
            let registered = crate::machines::daemons::outputs(&manager, service, None, daemon.schedule.clone().map(|schedule| (schedule, daemon.timeout)), previous);
            step.settle_part(&address, registered);
        });
        Ok(())
    }

    async fn bound_daemon(&self, name: &Name, owner: &Address) -> Result<Outputs, DeploymentError> {
        let LocalEnvironment { document, resources, held, bound, .. } = self.environment;
        let daemon = resources.daemons.iter().find(|daemon| daemon.id.name() == name).ok_or_else(|| missing(name))?;
        let state = self.claim.state();
        let (manager, prefix, services, _) = self.environment.daemons()?;
        let values = LocalValues::new(Values { document, environment: None, secrets: &held.names }, None, &resources.instances, &state.services);
        let environment = values.environment(owner, &daemon.env)?;
        let previous = state.record(owner).and_then(|record| record.outputs());
        supervise_bound(&manager, &prefix, None, services, (name, daemon.schedule.clone().map(|schedule| (schedule, daemon.timeout)), previous, None), environment, *bound).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { project, bound, .. } = self.environment;
        let Some(Engine { docker, daemon, observed, .. }) = self.engine.get() else { return Ok(()) };
        let services = &self.services;
        let blocked = unmounted(step, &self.environment.resources.dependencies(self.environment.document));
        self.unread.lock().extract_if(.., |(owner, _)| matches!(owner.root(), Segment::Instance(_))).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let prepare = async |taken: &BTreeSet<NonZero<u16>>, owners: Option<&BTreeSet<Address>>| {
            let observed = match owners {
                None => observed.clone(),
                Some(_) => docker.observe_project(project, *bound).await?,
            };
            let (record, replaced, operations) = self.environment.operations(services, (docker, daemon, self.project.owner.as_ref()), observed, &self.claim.state(), Some(self.claim), taken).await?;
            let operations = operations.of(|owner| !blocked.contains(owner))?;
            let drawn = services.names().filter(|name| !blocked.contains(&services.address(name)) && owners.is_none_or(|owners| owners.contains(&services.address(name))));
            let drawn = drawn.filter_map(|name| Some((name.clone(), record.instances.get(name)?.clone()))).collect::<Vec<_>>();
            let drawing = self.claim.update(|next| {
                operations.record(self.claim, None, &mut next.volumes);
                next.services.instances.extend(drawn);
                Ok::<_, DeploymentError>(())
            });
            drawing.await?;
            let mut session = self.session.lock();
            session.moved = replaced.into_iter().chain(core::mem::take(&mut session.moved)).collect();
            Ok(operations)
        };
        let started = start(docker, project, *bound, &services.reserved_ports(), prepare, self.claim, step).await;
        DeploymentError::cleaned(started, stamp(self.claim, docker, None).await)
    }

    async fn contents(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let instance = resources.instances.iter().find(|held| held.address() == *address).ok_or_else(|| missing(address))?;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        let refused = self.unread.lock().extract_if(.., |(owner, _)| instance.shares.iter().any(|share| share.owner == *owner)).collect::<Vec<_>>();
        let is_whole = refused.is_empty();
        refused.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        self.services.reconcile(document, &self.engine()?.docker, &self.proxies, self.claim, (instance.name(), is_whole), Some(settled)).await.map(drop)
    }

    async fn bound_container(&self, address: &Address, name: &Name) -> Result<Outputs, DeploymentError> {
        let LocalEnvironment { document, resources, host, project, bound, held, .. } = self.environment;
        let Engine { docker, daemon, .. } = self.engine()?;
        let container = resources.containers.iter().find(|container| container.id.name() == name).ok_or_else(|| missing(name))?;
        let state = self.claim.state();
        let observed = docker.observe_project(project, *bound).await?;
        let values = LocalValues::new(Values { document, environment: None, secrets: &held.names }, Some(project), &resources.instances, &state.services);
        let environment = values.environment(address, &container.env)?;
        let reference = container.image.as_ref();
        let mut images = containers::resolve_images((docker, &daemon.platform), [reference], self.environment.registry().await?, *bound).await?;
        let pinned = images.remove(reference).ok_or_else(|| missing(reference))??;
        let image = |_: &oci_spec::distribution::Reference| Ok(pinned.clone());
        let declared = slice::from_ref(container);
        let mounts = containers::mounts(Some(self.claim), &state.volumes, (docker, project, &observed), None, declared, &image).await?;
        let environments = BTreeMap::from([(address.clone(), Ok(environment))]);
        let target = ContainerHost {
            files: host,
            docker,
            daemon,
            machine: None,
            declared,
            ingress: None,
            private: None,
            mounts,
            environments,
            authorities: BTreeMap::new(),
            lifetime: ServiceLifetime::Durable,
        };
        let applied = containers::apply_bound(project, &target, address, *bound, observed, image, async |_| Ok(())).await;
        let stamped = stamp(self.claim, docker, None).await;
        both(applied, stamped).map(|(outputs, ())| outputs)
    }

    async fn relay(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { resources, project, bound, .. } = self.environment;
        let (state, mut relay) = (self.claim.state(), Relays::new(&resources.instances));
        let runtime = (&self.engine()?.docker, project);
        let expecting = awaited(runtime, resources.instances.iter().map(Instance::name), &state.services, *bound).await?;
        let restoring = crate::continuity::lost_machine::databases_awaiting(&state)?;
        relay.retain(runtime, (&state.services, &restoring), expecting, *bound).await?;
        self.session.lock().relays = Kept(relay.start(&state.services)?);
        Ok(())
    }

    // --- [APPS]

    async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, bound, held: secrets, .. } = self.environment;
        let (LocalApp { app, acquired: held }, Engine { docker, daemon, .. }) = (self.app(name)?, self.engine()?);
        let acquiring = async {
            let capture = match app.source {
                Source::Image(_) => None,
                Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => {
                    let sources = self
                        .sources
                        .get_or_try_init(async || {
                            let apps = document.apps.iter().collect::<Vec<_>>();
                            Sources::open(host, &document.apps, &apps, *bound, &secrets.names).await
                        })
                        .await?;
                    let written = sources.write(&document.apps, app).await?;
                    self.session.lock().files.extend(written);
                    Some(sources.capture(&document.backend, app, nev![daemon.platform.clone()], Some((docker, &daemon.platform)), &secrets.names).await?)
                }
            };
            let source = capture.as_ref().map(|capture| capture.definition().digest());
            let image = image((docker, &daemon.platform), self.environment.registry().await?, (&self.project, app), capture, &secrets.names).await?;
            let source = source.unwrap_or_else(|| image.reference.digest.clone());
            Ok(Acquired { image, source })
        };
        let (acquired, settled) = tokio::join!(Box::pin(acquiring), settle_interrupted(docker, self.claim, Some(slice::from_ref(*app)), false));
        let (acquired, ()) = both(acquired, settled)?;
        drop(held.set(acquired));
        Ok(())
    }

    fn configured<'held>(&'held self, held: &'held LocalApp<'run>, name: &Name, process: &Process) -> Result<(&'held Runnable, Configuration), DeploymentError> {
        let LocalEnvironment { document, resources, held: secrets, .. } = self.environment;
        let values = Values { document, environment: None, secrets: &secrets.names };
        let state = self.claim.state();
        let bridge = (!matches!(held.app.source, Source::Files(_))).then_some(&self.project);
        let local = LocalValues::new(values, bridge, &resources.instances, &state.services);
        Ok((&held.acquired()?.image, configuration::local(&local, held.app, (name, process))?))
    }

    async fn launch(&self, held: &LocalApp<'run>, name: &Name, process: &Process) -> Result<(), DeploymentError> {
        let (host, (image, configuration)) = (self.host()?, self.configured(held, name, process)?);
        let workload = Workload { app: held.app, name, process, mode: Mode::Session, image, configuration: &configuration };
        let (launched, failed) = host.launch(&workload, &[None], &self.processes).await?;
        self.session.lock().processes.extend(launched);
        DeploymentError::all(failed)
    }

    fn register_process(&self, held: &LocalApp<'run>, name: &Name, process: &Process) -> Result<Outputs, DeploymentError> {
        let (host, (image, configuration)) = (self.host()?, self.configured(held, name, process)?);
        let device = process.gpus.map(gpu_request);
        Workload { app: held.app, name, process, mode: Mode::Task(device.as_ref()), image, configuration: &configuration }.deferred(host, None)
    }

    async fn run(&self, step: &mut Step<'_, Address, DeploymentError>, held: &LocalApp<'run>, name: &Name, process: &Process) -> Result<Outputs, DeploymentError> {
        let last = self.claim.state().last_runs.get(&step.change.address).cloned();
        let host = self.host()?;
        let task = Task { host, app: held.app, name, process, machine: None, device: process.gpus.map(gpu_request), last };
        let prepare = async { self.configured(held, name, process) };
        let address = step.change.address.clone();
        Box::pin(task.run(|_| Ok(host.docker), self.purpose(held, &address, process), prepare, step)).await
    }

    async fn purpose(&self, held: &LocalApp<'run>, address: &Address, process: &Process) -> Result<Purpose, DeploymentError> {
        let LocalEnvironment { document, resources, held: secrets, .. } = self.environment;
        let values = Values { document, environment: None, secrets: &secrets.names };
        let settings = values.settings(held.app, |name| secrets.names.get(name.as_ref()).cloned())?;
        let settings = settings.iter().map(|(name, value)| (name, value.expose_secret())).collect::<BTreeMap<_, _>>();
        let state = self.claim.state();
        let key = state.key().ok_or(DeploymentError::Unresolved("keys of the checkout's state"))?;
        let shares = data_shares(&resources.dependencies(document), &resources.instances, address);
        let data = data_identity(&state, &self.project, shares, |_| Ok(Some(&self.engine()?.docker))).await?;
        let env = values.specification(address, &key, held.app.environment(Some(process)))?;
        Ok(Purpose::Release { contents: sealed(&key, &(process, settings, env, &held.acquired()?.source))?, data })
    }

    async fn retire(&self, is_leaving: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let host = self.host()?;
        let is_declared = |held: &ContainerSummary| held.names.iter().flatten().any(|name| self.processes.contains(name.trim_start_matches('/')));
        host.retire(&[], host.observed.listed.iter().filter(|held| application(held).is_some_and(|owner| is_leaving(&owner)) && !is_declared(held)), false).await
    }

    async fn clean(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { host, lifetime, bound, .. } = self.environment;
        match lifetime {
            Lifetime::Kept => {
                cleanup::collect_if_due(&host.home).await;
                Ok(())
            }
            Lifetime::Session | Lifetime::Command => {
                let needed = self.apps.values().filter_map(|held| Some(held.acquired.get()?.image.reference.digest.clone())).collect::<Vec<_>>();
                discard_unneeded(&self.engine()?.docker, &self.project, &[], &needed, true, *bound).await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(subject: &(impl ToString + ?Sized)) -> DeploymentError { DockerError::Missing { subject: subject.to_string() }.into() }
