use core::net::IpAddr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, iproduct};
use nonempty_collections::{NEVec, NonEmptyIterator};
use oci_spec::image::Digest;
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};
use tokio::time::sleep;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, DockerError};
use zirbana_placement::resources::Run;
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_registry::platforms;
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::Deploying;
use super::graph::Assignment;
use super::hosts::{self, Host};
use crate::DeploymentError;
use crate::application::configuration::{self, Configuration};
use crate::application::container::{Mode, Workload, process_name, volume_name};
use crate::application::image::{Engine, Runnable};
use crate::application::process::Launch;
use crate::application::task::{Purpose, Task, TaskRun, data_identity, data_shares};
use crate::application::{AppHost, Runtime, launching};
use crate::ingress::{self, Backend, Gateway, Ingress, Publication, Published, ROUTES, dns, origin, publications, routed};
use crate::release::{Contents, MountPoint, Replica, Running, volumes};
use crate::state::{Claim, Snapshot};
use crate::storage::refused;
use crate::suppliers::Identities;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct AppRelease<'run> {
    pub app: Option<&'run App>,
    pub address: Address,
    pub launched: Mutex<Vec<(Name, Launch)>>,
    begun: &'run Snapshot,
    name: Name,
    action: Action,
    work: Value,
    is_protected: bool,
    identity: Option<Fingerprint>,
    hosts: BTreeSet<&'run Domain>,
    standing: Running,
    running: Mutex<Running>,
    runnable: OnceCell<BTreeMap<Name, (Runnable, Digest)>>,
    configurations: BTreeMap<Name, OnceCell<Configuration>>,
}

impl<'run> AppRelease<'run> {
    pub(super) fn new(
        name: &Name,
        app: Option<&'run App>,
        contents: Option<&Contents>,
        assignment: &'run Assignment<'run>,
        protected: &BTreeSet<Address>,
        begun: &'run Snapshot,
    ) -> Result<Self, DeploymentError> {
        let id = Address::from(Segment::App(name.clone()));
        let address = id.child(Segment::Release);
        let record = begun.record(&address);
        let work = contents.map(serde_json::to_value).transpose()?.unwrap_or_default();
        let read = |request: Option<&_>| Ok::<_, DeploymentError>(request.map(Running::read).transpose()?.flatten());
        let standing = read(record.and_then(|record| record.standing.as_ref()))?;
        let running = read(record.and_then(Record::open).filter(|open| open.work == work))?;
        let action = match (contents, &standing) {
            (None, _) => Action::Remove,
            (Some(_), None) => Action::Create,
            (Some(_), Some(_)) => Action::Update,
        };
        let standing = standing.unwrap_or_default();
        let on = assignment.placement.processes.iter().filter(|run| run.process.app.name() == name).flat_map(|run| run.on.keys().into_iter().map(|on| on.name().clone())).collect::<BTreeSet<_>>();
        let stored = standing.volumes.iter().filter(|(point, _)| on.contains(&point.replica.machine)).map(|(point, volume)| (point.clone(), volume.clone())).collect();
        let running = Mutex::new(running.unwrap_or_else(|| Running { volumes: stored, ..standing.clone() }));
        Ok(Self {
            app,
            address,
            launched: Mutex::default(),
            begun,
            name: name.clone(),
            action,
            work,
            is_protected: app.is_some() && protected.contains(&id),
            identity: contents.map(|contents| contents.identity),
            hosts: routed(&assignment.placement).remove(&id).into_iter().flatten().map(|route| &route.address.fqdn).collect(),
            standing,
            running,
            runnable: OnceCell::new(),
            configurations: on.into_iter().map(|host| (host, OnceCell::new())).collect(),
        })
    }

    fn declared(&self) -> Result<&'run App, DeploymentError> { self.app.ok_or_else(|| refused(&self.address, "belongs to an app that is no longer declared")) }

    fn is_free(&self, state: &Snapshot) -> bool { state.record(&self.address).and_then(Record::open).is_none_or(|open| open.work == self.work) }

    fn retires(&self, launched: &[(Name, Launch)]) -> bool {
        let mut serving = self.standing.routes.iter().flat_map(|held| held.backends.values().flatten());
        serving.any(|id| launched.iter().all(|(_, launch)| launch.id.as_ref() != Some(id)))
    }

    pub(super) fn images(&self) -> BTreeMap<Name, Digest> { self.runnable.get().into_iter().flatten().map(|(machine, (_, digest))| (machine.clone(), digest.clone())).collect() }

    fn runnable(&self, on: &Name) -> Result<&Runnable, DeploymentError> {
        self.runnable.get().and_then(|held| held.get(on)).map(|(runnable, _)| runnable).ok_or_else(|| refused(&self.address, format!("has no image on machine {on}")))
    }

    pub(super) fn concerns(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::App(app), ..] => *app == self.name,
            [Segment::Route(host)] => self.hosts.contains(host),
            _ => false,
        }
    }

    async fn advance(&self, claim: &Claim, change: impl FnOnce(&mut Running)) -> Result<(), DeploymentError> {
        let mut running = self.running.lock().await;
        let mut next = running.clone();
        change(&mut next);
        if next != *running {
            let receipt = serde_json::to_value(&next)?;
            claim.record(&self.address, |held| held.intend(self.action, self.work.clone(), receipt)).await?;
            *running = next;
        }
        Ok(())
    }

    async fn published(&self) -> Published {
        let (standing, running) = (self.standing.routes.clone(), self.running.lock().await.routes.clone());
        let open = running.filter(|held| standing.as_ref() != Some(held));
        Published { standing, open }
    }

    async fn complete(&self, claim: &Claim, containers: BTreeMap<Replica, String>) -> Result<Outputs, DeploymentError> {
        let running = self.running.lock().await;
        let receipt = serde_json::to_value(&*running)?;
        let released = Running {
            images: self.images(),
            containers,
            routes: running.routes.clone().filter(|held| !held.is_empty()),
            last_runs: claim.state().runs_of(&self.name),
            volumes: running.volumes.clone(),
        };
        let outputs = released.outputs()?;
        let settling = claim.record(&self.address, |held| {
            let is_same = |standing: &Request<Address>| standing.work == self.work && Running::read(standing).is_ok_and(|recorded| recorded.as_ref() == Some(&released));
            let is_recorded = held.open().is_none() && held.standing.as_ref().is_some_and(is_same);
            if !is_recorded {
                held.intend(self.action, self.work.clone(), receipt);
                held.complete(outputs.clone());
            }
            held.protect(self.is_protected);
        });
        settling.await?;
        Ok(outputs)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    fn app(&self, name: &Name) -> Result<&AppRelease<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| refused(&Segment::App(name.clone()).into(), "has no part in this release")) }

    fn apps_on<'host>(&'host self, runtime: &'host hosts::Runtime, docker: &'host Docker) -> AppHost<'host> {
        AppHost {
            docker,
            daemon: &runtime.daemon,
            project: &self.operator.project,
            observed: &runtime.settled,
            document: self.operator.document,
            environment: Some(self.named),
            bound: self.bound,
            claim: self.claim.id(),
        }
    }

    // --- [ARTIFACTS]

    pub(super) async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let held = self.app(name)?;
        let app = held.declared()?;
        held.is_free(&self.claim.state()).ok_or_else(|| refused(&held.address, "has the routes of an unfinished release. Its ingress machine could not restore the earlier ones"))?;
        let engines = held.configurations.keys().map(|on| {
            let host = self.host(on)?;
            let runtime = host.ready()?;
            Ok(Engine { machine: &host.machine.id, docker: &runtime.docker, platform: &runtime.daemon.platform, builds: &runtime.builds })
        });
        let engines = engines.collect::<Result<Vec<_>, DeploymentError>>()?;
        let declared = match &app.source {
            Source::Image(source) => Some(self.deployment.artifacts.images.get(&source.reference.reference).ok_or_else(|| DockerError::Missing { subject: source.reference.to_string() })?),
            Source::Base(_) | Source::Files(_) => None,
        };
        let is_shared = declared.is_some() || self.deployment.artifacts.builds.repository.is_some();
        let groups = engines.into_iter().into_group_map_by(|engine| match self.deployment.artifacts.builds.restored.get(name) {
            Some(_) => Some(engine.machine.to_string()),
            None => (!is_shared).then(|| platforms::display(engine.platform).to_string()),
        });
        let acquired = join_all(groups.into_values().filter_map(NEVec::try_from_vec).map(async |group| {
            let image = match declared {
                Some(image) => image.clone(),
                None => Box::pin(self.deployment.artifacts.builds.image(app, &group, &self.operator.held.names)).await?,
            };
            let acquiring = stream::iter(&group).map(async |engine| {
                let on = engine.machine.name();
                let acquired = engine.docker.acquire(&image, Some(engine.platform)).await;
                let runnable = acquired.map_err(|error| DeploymentError::from(error).at(Segment::Machine(on.clone())))?;
                Ok::<_, DeploymentError>((on.clone(), (Runnable::from(runnable), image.digest.clone())))
            });
            Ok::<_, DeploymentError>(acquiring.buffered(self.bound.get()).collect::<Vec<_>>().await)
        }));
        let acquired = Box::pin(acquired).await.into_iter().flat_map(|group| group.unwrap_or_else(|error| vec![Err(error)]));
        let (runnable, failed): (BTreeMap<_, _>, Vec<_>) = acquired.partition_result();
        DeploymentError::all(failed).map(|()| drop(held.runnable.set(runnable)))
    }

    // --- [PROCESSES]

    async fn configured(&self, held: &AppRelease<'run>, host: &Host<'_>) -> Result<Configuration, DeploymentError> {
        let id = &host.machine.id;
        let configuration = held.configurations.get(id.name()).ok_or_else(|| refused(&held.address, format!("places nothing on machine {}", id.name())))?;
        let configured = configuration.get_or_try_init(async || {
            let (app, connectivity, state) = (held.declared()?, self.connectivity()?, self.claim.state());
            let hosted = self.databases.iter().filter_map(|(&name, cell)| Some((name, cell.get()?))).collect();
            let target = (id, &host.ready()?.docker, &self.operator.project);
            let provided = connectivity.values(target, (self.operator.document, &self.placement, app), (&state.services, &hosted), &self.operator.held.names).await?;
            configuration::deployed((self.operator.document, self.named), app, provided, &self.operator.held.names)
        });
        configured.await.cloned()
    }

    pub(super) async fn run_process(&self, reference: &ProcessReference, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let run = self.placement.processes.iter().find(|run| run.process == *reference).ok_or_else(|| refused(&reference.into(), "is no longer declared"))?;
        let held = self.app(reference.app.name())?;
        if run.trigger.is_task() {
            return Box::pin(self.run_task(held, &reference.process, run.on.keys().next().0, step)).await;
        }
        let launching = run.on.iter().map(async |(on, copies)| Box::pin(self.launch(held, run, on, *copies)).await.map_err(|error| error.at(Segment::Machine(on.name().clone()))));
        DeploymentError::all(join_all(launching).await.into_iter().filter_map(Result::err)).map(|()| Outputs::default())
    }

    async fn launch(&self, held: &AppRelease<'run>, Run { process: reference, published, .. }: &Run, on: &Id<{ Kind::Machine }>, copies: NonZero<usize>) -> Result<(), DeploymentError> {
        let (host, app) = (self.host(on.name())?, held.declared()?);
        let (runtime, image, configuration) = (host.ready()?, held.runnable(on.name())?, self.configured(held, host).await?);
        let origin = if self.placement.is_routed(&reference.into()) { self.paths(|paths| origin(paths, on))? } else { None };
        let replicas = (1..=copies.get()).map(NonZero::new).collect::<Vec<_>>();
        let recorded = volumes(&self.claim.state())?;
        let mounted = iproduct!(&replicas, &image.volumes).map(|(&number, path)| {
            let point = MountPoint { replica: Replica { machine: on.name().clone(), process: reference.clone(), number }, path: path.clone() };
            volume_name(&self.operator.project, &point, &recorded).map(|volume| (point, volume))
        });
        let mounted = mounted.collect::<Result<BTreeMap<_, _>, _>>()?;
        let own = recorded.into_iter().filter(|(point, _)| point.replica.process.app == app.id && point.replica.machine == *on.name()).chain(mounted.clone());
        held.advance(self.claim, |next| next.volumes.extend(own)).await?;
        let running = Runtime { machine: on.name(), published: *published, origin, devices: &runtime.devices, release: self.release.revision, volumes: &mounted };
        let mode = Mode::Release(&running);
        let (name, process) = app.processes().find(|(declared, _)| **declared == reference.process).ok_or_else(|| DeploymentError::Unplanned { name: reference.process.clone() })?;
        let process = self.named.sized(reference, process);
        let workload = Workload { app, name, process: &process, mode, image, configuration: &configuration };
        let desired = self.wanted().map(|(.., unit)| unit).collect();
        let (started, failed) = self.apps_on(runtime, &runtime.docker).launch(&workload, &replicas, &desired).await?;
        let placed = started.iter().filter_map(|launch| replica(on.name(), launch)).collect::<BTreeMap<_, _>>();
        let advancing = held.advance(self.claim, |next| {
            if placed.iter().any(|(replica, id)| next.containers.get(replica) != Some(id)) {
                next.containers.extend(placed);
                next.images = held.images();
            }
        });
        held.launched.lock().await.extend(started.into_iter().map(|launch| (on.name().clone(), launch)));
        advancing.await?;
        DeploymentError::all(failed)
    }

    async fn run_task(&self, held: &AppRelease<'run>, name: &Name, on: &Id<{ Kind::Machine }>, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let (host, app) = (self.host(on.name())?, held.declared()?);
        let runtime = host.ready()?;
        let (name, process) = app.processes().find(|(declared, _)| *declared == name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        let address = &step.change.address;
        let engine = |run: &TaskRun| match &run.machine {
            Some(earlier) if earlier != on => self
                .host(earlier.name())
                .and_then(Host::ready)
                .map(|earlier| &earlier.docker)
                .map_err(|_| refused(address, format!("was started on {earlier}, which this run did not reach. Bring that machine back, or look at what the task did and settle its request"))),
            _ => Ok(&runtime.docker),
        };
        let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
        let process = self.named.sized(&reference, process);
        let device = runtime.devices.get(&(reference, NonZero::<usize>::MIN)).cloned();
        let task = Task { host: self.apps_on(runtime, &runtime.docker), app, name, process: &process, machine: Some(on.clone()), device, last: self.claim.state().last_runs.get(address).cloned() };
        let prepare = async { Ok((held.runnable(on.name())?, self.configured(held, host).await?)) };
        let purpose = async {
            let (contents, state) = (held.identity.ok_or_else(|| DeploymentError::Unplanned { name: held.name.clone() })?, self.claim.state());
            let shares = data_shares(&self.placement.dependencies, &self.placement.resources.instances, &app.id);
            let data = data_identity(&state.services, &self.operator.project, shares, |instance| {
                let serving = instance.placed.machine().map(|server| self.host(server.name())?.ready()).transpose()?;
                Ok(serving.map(|serving| &serving.docker))
            });
            Ok(Purpose::Release { contents, data: data.await? })
        };
        Box::pin(task.run(engine, purpose, prepare, step)).await
    }

    pub(super) fn wanted(&self) -> impl Iterator<Item = (&'run ProcessReference, &'run Id<{ Kind::Machine }>, String)> {
        let continuous = self.placement.processes.iter().filter(|run| !run.trigger.is_task());
        let copies = continuous.flat_map(|run| run.on.iter().flat_map(move |(on, copies)| (1..=copies.get()).map(move |replica| (&run.process, on, NonZero::new(replica)))));
        copies.map(|(process, on, replica)| (process, on, process_name(&self.operator.project, process.app.name(), &process.process, replica)))
    }

    // --- [TRAFFIC]

    pub(super) async fn open_gateway(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let has_moved = publications(&self.claim.state())?.iter().all(|(_, held)| held.gateway != host.machine.id);
        let left = self.leaving()?.into_iter().filter(|_| has_moved).filter_map(|earlier| self.host(&earlier).ok()?.runtime.get());
        let accounts = stream::iter(left).then(async |former| ingress::account(&former.docker, &self.operator.project).await).try_filter_map(async |held| Ok::<_, DeploymentError>(held));
        let account = pin!(accounts).try_next().await?;
        drop(self.ingress.set(Box::pin(self.entered(host, &host.ready()?.settled, account.as_deref())).await?));
        Ok(())
    }

    async fn entered<'seen>(&self, host: &'seen Host<'run>, observed: &'seen Observation, account: Option<&[u8]>) -> Result<Ingress<'seen>, DeploymentError> {
        let gateway = Gateway::new(&host.ready()?.docker, &self.operator.project, &host.machine.id);
        let ingress = Ingress { gateway, claim: self.claim, observed, environment: self.named, placement: &self.placement, proxy: OnceCell::new(), tunnels: Mutex::default(), bound: self.bound };
        ingress.open(self.exposure(host).await?, account, &self.claim.state()).await?;
        Ok(ingress)
    }

    pub(super) async fn leave_gateway(&self, name: &Name, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let host = self.host(name)?;
        if self.leaving()?.contains(name) {
            outlast(step, self.expiry(&self.claim.state(), |_| true)?).await?;
            return ingress::close(&host.ready()?.docker, &self.operator.project, self.bound).await.map(|()| Outputs::default());
        }
        let former = ingress::former(&self.placement, &self.claim.state())?;
        outlast(step, dns::expiry(&self.claim.state(), |address| matches!(address.segments(), [Segment::Route(named)] if former.contains(named)))?).await?;
        step.bounded(Box::pin(self.leave_entrances(host, &former))).await?.map(|()| Outputs::default())
    }

    async fn leave_entrances(&self, host: &Host<'run>, former: &BTreeSet<&Domain>) -> Result<(), DeploymentError> {
        let (docker, project, before) = (&host.ready()?.docker, &self.operator.project, self.claim.state());
        self.claim.admit().await?;
        let leaving = join_all(former.iter().map(async |named| Box::pin(dns::leave(project, &self.operator.accounts, &before, named)).await)).await;
        DeploymentError::all(leaving.into_iter().filter_map(Result::err))?;
        self.claim.update(|state| former.iter().try_for_each(|named| dns::settle(state, named))).await?;
        let observed = launching(docker.observe_project(project, self.bound).await?, BTreeSet::new());
        let entrance = Box::pin(self.entered(host, &observed, None)).await?;
        let publishing = routed(&self.placement).into_keys().map(async |owner| Box::pin(self.publish_again(&entrance, &owner)).await);
        DeploymentError::all(join_all(publishing).await.into_iter().filter_map(Result::err))
    }

    async fn publish_again<'seen>(&self, entrance: &Ingress<'seen>, owner: &Address) -> Result<(), DeploymentError>
    where 'run: 'seen {
        if let [Segment::App(name)] = owner.segments() {
            let standing = self.app(name)?.running.lock().await.routes.clone();
            return Box::pin(self.publish_app(entrance, name, Published { standing, open: None })).await;
        }
        let address = owner.child(Segment::Ingress);
        let held = Published { standing: self.claim.state().output(&address, ROUTES)?, open: None };
        let record = async |publication: &Publication| {
            let routes = serde_json::to_value(publication)?;
            let recording = self.claim.record(&address, |known| known.outputs_mut().map(|outputs| outputs.values.insert(ROUTES.to_owned(), routes)));
            Ok::<_, DeploymentError>(recording.await.map(drop)?)
        };
        Box::pin(self.publish(entrance, owner, &[], held, record)).await.map(drop)
    }

    fn entrance(&self) -> Result<&Ingress<'run>, DeploymentError> {
        self.ingress.get().ok_or_else(|| DeploymentError::Unsupported { target: self.named.id.name().clone(), reason: "the ingress proxy is not running".to_owned() })
    }

    pub(super) async fn connect_tunnel(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let tunnel = address.parent().unwrap_or_else(|| address.clone());
        let held = Identities::of(self.state, step).held(&tunnel)?.ok_or_else(|| refused(&tunnel, "has no recorded native identity"))?;
        self.entrance()?.connect(&tunnel, &held, &self.operator.accounts, step.remaining()?).await
    }

    pub(super) async fn route_app(&self, name: &Name) -> Result<(), DeploymentError> { Box::pin(self.publish_app(self.entrance()?, name, self.app(name)?.published().await)).await }

    async fn publish_app<'seen>(&self, entrance: &Ingress<'seen>, name: &Name, published: Published) -> Result<(), DeploymentError>
    where 'run: 'seen {
        let held = self.app(name)?;
        let launched = held.launched.lock().await;
        let backends = launched.iter().filter_map(|(host, launch)| Some((host.clone(), Backend { process: launch.reference.clone(), id: launch.id.clone()?, port: launch.port? })));
        let (backends, id) = (backends.collect::<Vec<_>>(), Segment::App(name.clone()).into());
        drop(launched);
        let record = async |publication: &Publication| held.advance(self.claim, |running| running.routes = Some(publication.clone())).await;
        self.publish(entrance, &id, &backends, published, record).await.map(drop)
    }

    pub(super) async fn publish_container(&self, owner: &Address, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let standing = step.standing().and_then(|outputs| outputs.values.get(ROUTES)).map(serde_path_to_error::deserialize).transpose()?;
        let held = Published { standing, open: step.receipt()? };
        let publication = self.publish(self.entrance()?, owner, &[], held, async |publication: &Publication| Ok(step.submit(publication).await?)).await?;
        Ok(Outputs::default().with(ROUTES, &publication)?)
    }

    async fn publish<'seen>(
        &self,
        entrance: &Ingress<'seen>,
        owner: &Address,
        backends: &[(Name, Backend)],
        held: Published,
        record: impl AsyncFnOnce(&Publication) -> Result<(), DeploymentError>,
    ) -> Result<Publication, DeploymentError>
    where
        'run: 'seen,
    {
        let engine = |name: &Name| -> Result<(&'seen Docker, Option<IpAddr>), DeploymentError> {
            let host = self.host(name)?;
            Ok((&host.ready()?.docker, self.paths(|paths| origin(paths, &host.machine.id))?))
        };
        let routes = routed(&self.deployment.assignment.placement).remove(owner).unwrap_or_default();
        let file = ingress::file(owner, &publications(&self.claim.state())?);
        entrance.publish(&file, &routes, engine, backends, held, record).await
    }

    pub(super) async fn announce(&self, host: &Domain, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        self.entrance()?.announce(host, &self.operator.accounts, step, self.state).await
    }

    // --- [COMMITS]

    pub(super) async fn release_app(&self, name: &Name, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let held = self.app(name)?;
        let needs = step.incomplete().into_iter().cloned().collect::<BTreeSet<_>>();
        if needs.is_empty() && held.retires(&held.launched.lock().await) {
            outlast(step, self.expiry(&self.claim.state(), |address| held.concerns(address))?).await?;
        }
        self.settle_app(held, needs, None).await
    }

    pub(super) async fn settle_app(&self, held: &AppRelease<'run>, needs: BTreeSet<Address>, within: Option<Duration>) -> Result<Outputs, DeploymentError> {
        let Some(app) = held.app else { return self.finish_app(&BTreeSet::from([held.name.clone()]), &[], within).await.map(|()| Outputs::default()) };
        if !needs.is_empty() {
            return self.restore_app(held, app, needs, within).await;
        }
        let launched = held.launched.lock().await;
        let outputs = held.complete(self.claim, launched.iter().filter_map(|(machine, launch)| replica(machine, launch)).collect()).await?;
        self.finish_app(&app.names().cloned().collect(), &launched, within).await.map(|()| outputs)
    }

    async fn finish_app(&self, names: &BTreeSet<Name>, launched: &[(Name, Launch)], within: Option<Duration>) -> Result<(), DeploymentError> {
        let finishing = self
            .hosts
            .iter()
            .filter_map(|(&on, host)| Some((on, host.runtime.get()?)))
            .map(async |(on, runtime)| self.apps_on(runtime, &runtime.docker(within)).finish(names, &here(launched, on)).await.map_err(|error| error.at(Segment::Machine(on.clone()))));
        DeploymentError::all(join_all(finishing).await.into_iter().filter_map(Result::err))
    }

    async fn restore_app(&self, held: &AppRelease<'run>, app: &App, needs: BTreeSet<Address>, within: Option<Duration>) -> Result<Outputs, DeploymentError> {
        if !held.is_free(&self.claim.state()) {
            return Err(DeploymentError::Unreleased { app: held.name.clone(), needs });
        }
        if let Some(open) = held.published().await.open {
            Gateway::new(&self.host(open.gateway.name())?.ready()?.docker(within), &self.operator.project, &open.gateway).restore(&open).await?;
        }
        let is_serving = self.running_apps().contains_key(app.id.name());
        let wanted = self.wanted().filter(|(process, ..)| process.app == app.id).collect::<Vec<_>>();
        let restoring = self.hosts.iter().filter_map(|(&on, host)| Some((on, host.runtime.get()?))).map(async |(on, runtime)| {
            let units = wanted.iter().filter(|(_, machine, _)| machine.name() == on).map(|(.., unit)| unit.as_str()).collect::<BTreeSet<_>>();
            self.apps_on(runtime, &runtime.docker(within)).withdraw(&units, is_serving).await.map_err(|error| error.at(Segment::Machine(on.clone())))
        });
        DeploymentError::all(join_all(restoring).await.into_iter().filter_map(Result::err))?;
        let processes = wanted.into_iter().map(|(process, ..)| Address::from(process)).collect::<BTreeSet<_>>();
        let before = processes.iter().filter_map(|process| Some((process.clone(), held.begun.record(process)?.clone())));
        let undone = self.claim.update(|draft| {
            draft.records.retain(|address, _| !processes.contains(address));
            draft.records.extend(before);
            draft.records.get_mut(&held.address).into_iter().for_each(|record| record.reject(format!("{} did not finish", needs.iter().format(", "))));
            Ok::<_, StateFailure>(())
        });
        undone.await?;
        Err(DeploymentError::Unreleased { app: held.name.clone(), needs })
    }
}

pub(super) async fn outlast(step: &mut Step<'_, Address, DeploymentError>, remaining: Option<Duration>) -> Result<(), DeploymentError> {
    Ok(OptionFuture::from(remaining.map(|left| step.idle(sleep(left)))).await.transpose().map(drop)?)
}

fn here<'run>(launched: &'run [(Name, Launch)], on: &Name) -> Vec<&'run Launch> { launched.iter().filter(|(held, _)| held == on).map(|(_, launch)| launch).collect() }

fn replica(machine: &Name, Launch { reference, replica, id, .. }: &Launch) -> Option<(Replica, String)> {
    Some((Replica { machine: machine.clone(), process: reference.clone(), number: *replica }, id.clone()?))
}
