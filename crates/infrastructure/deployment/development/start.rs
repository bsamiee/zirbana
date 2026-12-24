use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::sync::nonpoison::Mutex;

use futures::future::{OptionFuture, join_all};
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
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::dependencies::Relation;
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_provisioning::execution::{Execution, Outputs, Step};
use zirbana_state::records::Fingerprint;

use super::{Lifetime, LocalEnvironment, Session, cleanup, guest, sessions};
use crate::application::configuration::{self, Configuration, inherited};
use crate::application::container::{Mode, Workload, gpu_request, process_name};
use crate::application::image::{Runnable, Sources, image};
use crate::application::process::Launch;
use crate::application::task::{Task, settle_interrupted};
use crate::application::{AppHost, application, launching, seeds};
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::install_local;
use crate::machines::daemons::supervise;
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

pub(super) struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    claim: &'run Claim,
    project: Project,
    inputs: SchemaInputs,
    refused: BTreeSet<Address>,
    unread: Mutex<Vec<(Address, DeploymentError)>>,
    engine: OnceCell<Engine>,
    lease: SetOnce<tokio::sync::Mutex<Client<UnixStream>>>,
    sources: OnceCell<Sources>,
    images: BTreeMap<&'run Name, (&'run App, OnceCell<Runnable>)>,
    proxies: tokio::sync::Mutex<()>,
    session: Mutex<Session>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Starting<'run> {
    pub(super) async fn new(environment: &'run LocalEnvironment<'run>, claim: &'run Claim) -> Result<Self, DeploymentError> {
        let (project, (inputs, uncaptured)) = (environment.owned()?, environment.schemas().await);
        let unread = uncaptured.into_iter().chain(environment.resolved(&inputs).1).collect::<Vec<_>>();
        Ok(Self {
            environment,
            claim,
            project,
            inputs,
            refused: unread.iter().map(|(owner, _)| owner.clone()).collect(),
            unread: Mutex::new(unread),
            engine: OnceCell::new(),
            lease: SetOnce::new(),
            sources: OnceCell::new(),
            images: environment.document.apps.iter().map(|app| (app.id.name(), (app, OnceCell::new()))).collect(),
            proxies: tokio::sync::Mutex::default(),
            session: Mutex::new(Session { home: environment.host.home.clone(), ..Session::default() }),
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
                let (app, _) = self.app(app)?;
                let (name, process) = app.processes().find(|(held, _)| *held == name).ok_or_else(|| missing(name))?;
                if process.run.is_task() {
                    return Box::pin(self.run(step, app, name, process)).await;
                }
                step.bounded(Box::pin(self.launch(app, name, process))).await?
            }
            [Segment::App(name), Segment::Release] => step.bounded(self.retire(name)).await?,
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    pub(super) fn ended(self, Execution { completed, failed, withheld }: Execution<Address, DeploymentError>, ended: Option<DeploymentError>) -> Session {
        let (session, record) = (self.session.into_inner(), self.claim.state().contents.record.clone());
        let is_running = |name: &Name| completed.contains_key(&record.address(name).child(Segment::Runtime));
        let ports = record.instances.iter().filter(|(name, _)| is_running(name)).map(|(name, held)| (name.clone(), held.ports.clone())).collect();
        let released = completed.keys().filter_map(|address| ProcessReference::try_from(address).ok()).filter_map(|reference| {
            let (app, image) = self.images.get(reference.app.name())?;
            app.processes().find(|(name, process)| **name == reference.process && matches!(process.run, Trigger::Release))?;
            let name = process_name(&self.project, app.id.name(), &reference.process, None);
            Some(Launch::completed(reference, name, image.get()?.reference.digest.clone()))
        });
        let mut launched = session.processes;
        launched.sort_by(|left, right| left.reference.app.cmp(&right.reference.app));
        Session {
            held: self.lease.into_inner().map(tokio::sync::Mutex::into_inner),
            processes: released.chain(launched).collect(),
            ports,
            record,
            outcome: Outcome::unfinished(failed, withheld, ended),
            ..session
        }
    }

    fn app(&self, name: &Name) -> Result<&(&'run App, OnceCell<Runnable>), DeploymentError> { self.images.get(name).ok_or_else(|| missing(name)) }

    fn engine(&self) -> Result<&Engine, DeploymentError> { self.engine.get().ok_or_else(|| missing(&"a local Docker engine")) }

    fn host(&self) -> Result<AppHost<'_>, DeploymentError> {
        let Engine { docker, daemon, settled, .. } = self.engine()?;
        Ok(AppHost { docker, daemon, project: &self.project, observed: settled, bound: self.environment.bound })
    }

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
        let rebound = checkout.clone().map(|checkout| checkout.bound(&docker, id)).transpose()?.filter(|next| checkout.as_ref() != Some(next));
        let binding = rebound.map(|next| {
            self.claim.update(|state| {
                state.contents.checkout = Some(next);
                Ok::<_, DeploymentError>(())
            })
        });
        OptionFuture::from(binding).await.transpose()?;
        let observed = docker.observe_project(project, *bound).await?;
        let settled = launching(observed.clone(), BTreeSet::new());
        drop(self.engine.set(Engine { docker, daemon, observed, settled }));
        Ok(())
    }

    async fn supervise(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { host, resources, project, bound, .. } = self.environment;
        supervise((Machine::Local, &host.home), &host.root, (project, None), (&resources.daemons, &|daemon| !self.environment.keeps(&self.claim.state(), &daemon.into())), *bound).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { project, bound, .. } = self.environment;
        let Some(Engine { docker, daemon, observed, .. }) = self.engine.get() else { return Ok(()) };
        let services = self.environment.resolved(&self.inputs).0;
        core::mem::take(&mut *self.unread.lock()).into_iter().for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let prepare = async |taken: &BTreeSet<NonZero<u16>>, owners: Option<&BTreeSet<Address>>| {
            let observed = match owners {
                None => observed.clone(),
                Some(_) => docker.observe_project(project, *bound).await?,
            };
            let state = self.claim.state();
            let disposable = self.environment.disposable(observed, &state);
            let (record, replaced, operations) = self.environment.operations(&services, docker, daemon, disposable, state.contents.record.clone(), taken).await?;
            let drawn = services.names().filter(|name| owners.is_none_or(|owners| owners.contains(&services.address(name))));
            let drawn = drawn.filter_map(|name| Some((name.clone(), record.instances.get(name)?.clone()))).collect::<Vec<_>>();
            let drawing = self.claim.update(|next| {
                next.contents.record.instances.extend(drawn);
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
        let instance = resources.instances.iter().find(|held| held.address() == *address).map(Instance::name).ok_or_else(|| missing(address))?;
        let services = self.environment.resolved(&self.inputs).0.contents(instance, |_| true);
        let _writing = OptionFuture::from(services.shares_a_proxy().then(|| self.proxies.lock())).await;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        let is_whole = resources.instances.iter().filter(|held| held.name() == instance).flat_map(|held| &held.shares).all(|share| !self.refused.contains(&share.owner));
        let record = self.claim.state().contents.record.clone();
        let failures = seeds::reconcile(&services, (&self.engine()?.docker, &record), (document, &resources.instances), None, is_whole, self.claim, settled).await?;
        DeploymentError::all(failures.into_iter().map(|(_, error)| error))
    }

    async fn relay(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, resources, project, bound, .. } = self.environment;
        let record = self.claim.state().contents.record.clone();
        let mut relay = routes(&resources.instances, &document.backend)?;
        relay.retain((&self.engine()?.docker, project), &record, *bound).await?;
        let started = relay.start(&record).await?;
        self.session.lock().relays = Some(started);
        Ok(())
    }

    // --- [APPS]

    async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, bound, .. } = self.environment;
        let ((app, cell), Engine { docker, daemon, .. }) = (self.app(name)?, self.engine()?);
        let acquiring = async {
            let capture = match app.source {
                Source::Image(_) => None,
                Source::Base(_) | Source::Files(_) => {
                    let apps = document.apps.iter().collect::<Vec<_>>();
                    let sources = self.sources.get_or_try_init(async || Sources::open(host, &apps, *bound).await).await?;
                    let written = sources.write(app).await?;
                    self.session.lock().files.extend(written);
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

    fn configured(&self, app: &App) -> Result<(&Runnable, Configuration), DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let image = self.app(app.id.name())?.1.get().ok_or_else(|| missing(&app.id))?;
        Ok((image, configuration::local((document, &self.project), app, &resources.instances, &self.claim.state().contents.record)?))
    }

    fn desired(&self) -> BTreeSet<String> {
        let apps = &self.environment.document.apps;
        let continuous = apps.iter().flat_map(|app| app.processes().filter(|(_, process)| !process.run.is_task()).map(move |(name, _)| (app.id.name(), name)));
        continuous.map(|(app, name)| process_name(&self.project, app, name, None)).collect()
    }

    async fn launch(&self, app: &App, name: &Name, process: &Process) -> Result<(), DeploymentError> {
        let (host, (image, configuration)) = (self.host()?, self.configured(app)?);
        let (launched, failed) = host.launch(&Workload { app, name, process, mode: Mode::Session, image, configuration: &configuration }, &[None], &self.desired()).await?;
        self.session.lock().processes.extend(launched);
        DeploymentError::all(failed)
    }

    async fn run(&self, step: &mut Step<'_, Address, DeploymentError>, app: &App, name: &Name, process: &Process) -> Result<Outputs, DeploymentError> {
        let record = self.claim.state().contents.record.clone();
        let device = process.gpus.map(gpu_request);
        let task = Task { host: self.host()?, app, name, process, machine: None, device, instances: &self.environment.resources.instances, record: &record };
        Box::pin(task.run(self.identity(app, process), async { self.configured(app) }, step)).await
    }

    async fn identity(&self, app: &App, process: &Process) -> Result<Fingerprint, DeploymentError> {
        let LocalEnvironment { document, resources, .. } = self.environment;
        let (image, _) = self.configured(app)?;
        let settings = inherited(app).ok().map(|settings| settings.into_iter().map(|(name, value)| (name.to_string(), OsString::into_encoded_bytes(value))).collect::<BTreeMap<_, _>>());
        let (dependencies, owner) = (resources.dependencies(document), Address::from(&app.id));
        let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == owner).map(|link| &link.to).collect::<BTreeSet<_>>();
        let shares = resources.instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), share)));
        let identities = join_all(shares.filter(|(_, share)| needed.contains(&share.owner)).map(|(instance, share)| self.share(instance, share))).await;
        let identities = identities.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(Fingerprint::of(&(process, settings, &image.reference.digest, identities))?)
    }

    async fn share(&self, instance: &Name, share: &Share) -> Result<Value, DeploymentError> {
        let state = self.claim.state();
        let stored = state.contents.record.stored(instance)?.instance;
        let database = match share.kind {
            ShareKind::Database { .. } => Some(seeds::database_identity(&self.engine()?.docker, &self.environment.project, instance, share.object()).await?),
            _ => None,
        };
        Ok(serde_json::to_value((stored.shares.get(&share.native_name), stored.volume_created_at, database))?)
    }

    async fn retire(&self, name: &Name) -> Result<(), DeploymentError> {
        let (host, (app, _)) = (self.host()?, self.app(name)?);
        let listed = host.docker.project_containers(&self.project).await?;
        let launched = self.session.lock().processes.iter().filter(|launch| launch.reference.app == app.id).cloned().collect::<Vec<_>>();
        let of_app = listed.iter().filter(|held| application(held).is_some_and(|owner| app.names().any(|known| *known == owner)));
        host.retire(&launched.iter().collect::<Vec<_>>(), of_app, false).await
    }

    async fn clean(&self) -> Result<(), DeploymentError> {
        if self.environment.lifetime == Lifetime::Kept {
            cleanup::collect_if_due(&self.environment.host.home).await;
            return Ok(());
        }
        let host = self.host()?;
        let listed = host.docker.project_containers(&self.project).await?;
        host.retire(&[], listed.iter().filter(|held| application(held).is_some_and(|app| !self.images.contains_key(&app))), false).await
    }
}

fn missing(subject: &(impl ToString + ?Sized)) -> DeploymentError { DockerError::Missing { subject: subject.to_string() }.into() }
