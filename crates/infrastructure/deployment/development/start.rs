use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerSummary, Network};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::nev;
use serde_json::Value;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::app::source::Source;
use zirbana::names::Name;
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_docker::images::Image;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_machine::Machine;
use zirbana_placement::dependencies::Relation;
use zirbana_placement::services::ShareKind;
use zirbana_provisioning::execution::{Execution, Outputs, Step};
use zirbana_state::records::Fingerprint;

use super::{Lifetime, LocalEnvironment, Session, cleanup, guest};
use crate::DeploymentError;
use crate::application::configuration::{self, Configuration, inherited};
use crate::application::container::{Mode, Workload, gpu_request, process_name};
use crate::application::image::{Runnable, Sources, built, built_app, image};
use crate::application::process::Launch;
use crate::application::seeds::{Contents, database_identity};
use crate::application::task::{Task, settle_interrupted};
use crate::application::{AppHost, application, launching};
use crate::disclosure::Kept;
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::install_local;
use crate::machines::daemons::{manager, supervise};
use crate::rollout::Outcome;
use crate::services::Services;
use crate::services::ports::{settle, start};
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::Claim;
use crate::worker::routes;

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: Docker,
    daemon: Daemon,
    observed: Observation,
    settled: Observation,
}

struct LocalApp<'run> {
    app: &'run App,
    image: OnceCell<Runnable> = OnceCell::const_new(),
    configuration: OnceCell<Configuration> = OnceCell::const_new(),
    needed: OnceCell<Vec<Value>> = OnceCell::const_new(),
}

impl LocalApp<'_> {
    fn image(&self) -> Result<&Runnable, DeploymentError> { self.image.get().ok_or_else(|| missing(&self.app.id)) }
}

pub(super) struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    claim: &'run Claim,
    reached: Option<(Docker, Daemon)>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Starting<'run> {
    pub(super) async fn new(environment: &'run LocalEnvironment<'run>, claim: &'run Claim, reached: Option<(Docker, Daemon)>) -> Result<Self, DeploymentError> {
        let (project, apps) = (environment.owned()?, &environment.document.apps);
        let (inputs, uncaptured) = environment.schemas().await;
        let (services, unresolved) = environment.resolved(&inputs);
        let continuous = apps.iter().flat_map(|app| app.processes().filter(|(_, process)| !process.run.is_task()).map(move |(name, _)| (app.id.name(), name)));
        Ok(Self {
            environment,
            claim,
            reached,
            processes: continuous.map(|(app, name)| process_name(&project, app, name, None)).collect(),
            project,
            inputs,
            services,
            unread: Mutex::new(uncaptured.into_iter().chain(unresolved).collect()),
            engine: OnceCell::new(),
            sources: OnceCell::new(),
            apps: apps.iter().map(|app| (app.id.name(), LocalApp { app, .. })).collect(),
            proxies: tokio::sync::Mutex::default(),
            session: Mutex::new(Session { home: environment.host.home.clone(), ..Session::default() }),
        })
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
            [Segment::App(name), Segment::Process(process)] => {
                let held = self.app(name)?;
                let (name, process) = held.app.processes().find(|(declared, _)| *declared == process).ok_or_else(|| missing(process))?;
                if process.run.is_task() {
                    return Box::pin(self.run(step, held, name, process)).await;
                }
                step.bounded(Box::pin(self.launch(held, name, process))).await?
            }
            [Segment::App(name), Segment::Release] => {
                let LocalApp { app, .. } = self.app(name)?;
                step.bounded(self.retire(|owner| app.names().any(|known| known == owner))).await?
            }
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    pub(super) fn ended(self, Execution { completed, failed, withheld }: Execution<Address, DeploymentError>, ended: Option<DeploymentError>) -> Session {
        let (session, record) = (self.session.into_inner(), self.claim.state().services.clone());
        let is_running = |name: &Name| completed.contains_key(&record.address(name).child(Segment::Runtime));
        let ports = record.instances.iter().filter(|(name, _)| is_running(name)).map(|(name, held)| (name.clone(), held.ports.clone())).collect();
        let released = completed.keys().filter_map(|address| ProcessReference::try_from(address).ok()).filter_map(|reference| {
            let LocalApp { app, image, .. } = self.apps.get(reference.app.name())?;
            app.processes().find(|(name, process)| **name == reference.process && matches!(process.run, Trigger::Release))?;
            let name = process_name(&self.project, app.id.name(), &reference.process, None);
            Some(Launch::completed(reference, name, image.get()?.reference.digest.clone()))
        });
        let launched = session.processes.into_iter().sorted_by(|left, right| left.reference.cmp(&right.reference));
        Session { processes: released.chain(launched).collect(), ports, record: Kept(record), outcome: Outcome::unfinished(failed, withheld, ended), ..session }
    }

    fn app(&self, name: &Name) -> Result<&LocalApp<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| missing(name)) }

    fn engine(&self) -> Result<&Engine, DeploymentError> { self.engine.get().ok_or_else(|| missing(&"a local Docker engine")) }

    fn host(&self) -> Result<AppHost<'_>, DeploymentError> {
        let Engine { docker, daemon, settled, .. } = self.engine()?;
        Ok(AppHost { docker, daemon, project: &self.project, observed: settled, bound: self.environment.bound })
    }

    // --- [ENGINE]

    async fn prepare(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, project, lifetime, bound, .. } = self.environment;
        let (home, needs) = (EngineHome::User(&host.home), self.environment.needs_docker());
        let reached = match &self.reached {
            Some(reached) => Some(reached.clone()),
            None => {
                guest::converge(document, host, needs, *bound).await?;
                if needs { Some(guest::docker(home).await?) } else { guest::observe(home).await? }
            }
        };
        let Some((docker, daemon)) = reached else { return Ok(()) };
        let checkout = self.claim.state().checkout.clone().map(|checkout| checkout.bound(&docker, daemon.info.id.as_deref())).transpose()?;
        let binding = self.claim.update(|state| {
            state.checkout = checkout;
            Ok::<_, DeploymentError>(())
        });
        binding.await?;
        let (runs_apps, network) = (*lifetime == Lifetime::Session && !document.apps.is_empty(), self.project.network());
        let observed = docker.observe_project(project, *bound).await?;
        let observed = if runs_apps && !observed.replacing(project).is_empty() {
            docker.recover_replacements(&self.project, |_| true).await?;
            docker.observe_project(project, *bound).await?
        } else {
            observed
        };
        let is_absent = runs_apps && observed.networks.iter().all(|held| held.name.as_ref() != Some(&network.name));
        let created = OptionFuture::from(is_absent.then(|| docker.ensure_network(&project.namespace, network.clone()))).await.transpose()?;
        let joined = created.map(|id| Network { id: Some(id), name: Some(network.name), labels: network.labels, ..Network::default() });
        let observed = Observation { networks: observed.networks.into_iter().chain(joined).collect(), ..observed };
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
        let services = &self.services;
        core::mem::take(&mut *self.unread.lock()).into_iter().for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let prepare = async |taken: &BTreeSet<NonZero<u16>>, owners: Option<&BTreeSet<Address>>| {
            let observed = match owners {
                None => observed.clone(),
                Some(_) => docker.observe_project(project, *bound).await?,
            };
            let state = self.claim.state();
            let disposable = self.environment.disposable(observed, &state);
            let (record, replaced, operations) = self.environment.operations(services, docker, daemon, disposable, state.services.clone(), taken).await?;
            let drawn = services.names().filter(|name| owners.is_none_or(|owners| owners.contains(&services.address(name))));
            let drawn = drawn.filter_map(|name| Some((name.clone(), record.instances.get(name)?.clone()))).collect::<Vec<_>>();
            let drawing = self.claim.update(|next| {
                next.services.instances.extend(drawn);
                Ok::<_, DeploymentError>(())
            });
            drawing.await?;
            let mut session = self.session.lock();
            session.moved = replaced.into_iter().chain(core::mem::take(&mut session.moved)).collect();
            Ok((record, operations))
        };
        start(docker, project, *bound, &services.reserved_ports(), prepare, self.claim, step).await
    }

    async fn contents(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let instance = resources.instances.iter().find(|held| held.address() == *address).ok_or_else(|| missing(address))?;
        let (services, refused) = self.environment.resolved(&self.inputs);
        let is_whole = instance.shares.iter().all(|share| refused.iter().all(|(owner, _)| *owner != share.owner));
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        let contents = Contents { docker: &self.engine()?.docker, document, instances: &resources.instances, assigned: None, proxies: &self.proxies, claim: self.claim };
        contents.reconcile(&services.contents(instance.name(), |_| true), is_whole, settled).await
    }

    async fn relay(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, resources, project, bound, .. } = self.environment;
        let (state, mut relay) = (self.claim.state(), routes(&resources.instances, &document.backend)?);
        relay.retain((&self.engine()?.docker, project), &state.services, *bound).await?;
        let started = relay.start(&state.services).await?;
        self.session.lock().relays = Kept(Some(started));
        Ok(())
    }

    // --- [APPS]

    async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, bound, .. } = self.environment;
        let (LocalApp { app, image: held, .. }, Engine { docker, daemon, .. }) = (self.app(name)?, self.engine()?);
        let acquiring = async {
            let capture = match app.source {
                Source::Image(_) => None,
                Source::Base(_) | Source::Files(_) => {
                    let apps = document.apps.iter().collect::<Vec<_>>();
                    let sources = self.sources.get_or_try_init(async || Sources::open(host, &apps, *bound).await).await?;
                    let written = sources.write(app).await?;
                    self.session.lock().files.extend(written);
                    Some(sources.capture(&self.project, app, nev![daemon.platform.clone()], Some((docker, &daemon.platform))).await?)
                }
            };
            image((docker, daemon), host, (&self.project, app), capture, *bound).await
        };
        let (acquired, settled) = tokio::join!(Box::pin(acquiring), settle_interrupted(docker, self.claim, Some(name), false));
        let (acquired, ()) = both(acquired, settled)?;
        drop(held.set(acquired));
        Ok(())
    }

    async fn configured<'held>(&'held self, held: &'held LocalApp<'run>) -> Result<(&'held Runnable, &'held Configuration), DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let configuring = held.configuration.get_or_try_init(async || configuration::local((document, &self.project), held.app, &resources.instances, &self.claim.state().services));
        Ok((held.image()?, configuring.await?))
    }

    async fn launch(&self, held: &LocalApp<'run>, name: &Name, process: &Process) -> Result<(), DeploymentError> {
        let (host, (image, configuration)) = (self.host()?, self.configured(held).await?);
        let workload = Workload { app: held.app, name, process, mode: Mode::Session, image, configuration };
        let (launched, failed) = host.launch(&workload, &[None], &self.processes).await?;
        self.session.lock().processes.extend(launched);
        DeploymentError::all(failed)
    }

    async fn run(&self, step: &mut Step<'_, Address, DeploymentError>, held: &LocalApp<'run>, name: &Name, process: &Process) -> Result<Outputs, DeploymentError> {
        let (state, device) = (self.claim.state(), process.gpus.map(gpu_request));
        let task = Task { host: self.host()?, app: held.app, name, process, machine: None, device, instances: &self.environment.resources.instances, record: &state.services };
        let prepare = async { self.configured(held).await.map(|(image, configuration)| (image, configuration.clone())) };
        Box::pin(task.run(self.identity(held, process), prepare, step)).await
    }

    async fn identity(&self, held: &LocalApp<'run>, process: &Process) -> Result<Fingerprint, DeploymentError> {
        let settings = inherited(held.app)?.into_iter().map(|(name, value)| (name, OsString::into_encoded_bytes(value))).collect::<BTreeMap<_, _>>();
        let needed = held.needed.get_or_try_init(|| self.needed(held.app)).await?;
        Ok(Fingerprint::of(&(process, settings, &held.image()?.reference.digest, needed))?)
    }

    async fn needed(&self, app: &App) -> Result<Vec<Value>, DeploymentError> {
        let LocalEnvironment { document, resources, project, .. } = self.environment;
        let (state, owner) = (self.claim.state(), Address::from(&app.id));
        let (docker, record) = (&self.engine()?.docker, &state.services);
        let dependencies = resources.dependencies(document);
        let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == owner).map(|link| &link.to).collect::<BTreeSet<_>>();
        let shares = resources.instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), share)));
        let identities = shares.filter(|(_, share)| needed.contains(&share.owner)).map(async |(instance, share)| {
            let stored = record.stored(instance)?.instance;
            let database = match share.kind {
                ShareKind::Database { .. } => Some(database_identity(docker, project, instance, share.object()).await?),
                _ => None,
            };
            Ok::<_, DeploymentError>(serde_json::to_value((stored.shares.get(&share.native_name), stored.volume_created_at, database))?)
        });
        join_all(identities).await.into_iter().collect()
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
                let retired = self.retire(|owner| self.apps.values().all(|held| held.app.names().all(|known| known != owner))).await;
                let is_current = |held: &Image, app: &Name| self.apps.get(app).is_some_and(|current| current.image.get().is_none_or(|current| held.has_digest(&current.reference.digest)));
                let is_needed = |held: &Image, image: &str| built_app(&self.project, image).is_none_or(|app| is_current(held, &app));
                let pruned = self.engine()?.docker.prune_images(Some(&built(&self.project)), is_needed, *bound).await;
                DeploymentError::cleaned(retired, pruned.map(drop).map_err(DeploymentError::from))
            }
        }
    }
}

fn missing(subject: &(impl ToString + ?Sized)) -> DeploymentError { DockerError::Missing { subject: subject.to_string() }.into() }
