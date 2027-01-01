use core::mem::take;
use core::pin::pin;
use core::time::Duration;
use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use futures::future::{OptionFuture, join_all};
use futures::stream;
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator};
use oci_spec::image::Digest;
use secrecy::SecretSlice;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::cluster::Cluster;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::Container;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{DockerError, NotReady};
use zirbana_placement::{placement::Placement, resources::Run};
use zirbana_provisioning::execution::{Execution, Step};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Withdrawal;
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resource;
use zirbana_registry::PinnedImage;
use zirbana_rollouts::autoscaling::{Cause, Desired};
use zirbana_rollouts::rollout::Strategy;
use zirbana_state::StateFailure;
use zirbana_state::records::{Fingerprint, Revision};

use super::Deploying;
use super::hosts::Host;
use crate::DeploymentError;
use crate::application::builders::{Engine, Engines};
use crate::application::image::Runnable;
use crate::application::task::{data_identity, data_shares};
use crate::application::{Platform, Runtime, Supply, Version};
use crate::changes::Protections;
use crate::errors::{both, refused};
use crate::host::boxed;
use crate::host::progress::{self, Phase};
use crate::machines::servers;
use crate::network::connectivity::{Probe, hosts::Reported};
use crate::network::ingress::{self, Entrances, dns};
use crate::operator::Claimed;
use crate::plan::graph::{Assignment, Planning, Readiness};
use crate::plan::inventory::Inventory;
use crate::plan::report::Plan;
use crate::plan::{Deployment, Executable, Extent};
use crate::releases::rollouts::Takeover;
use crate::services::hosts::Services;
use crate::state::release::{Contents, RefusedStart, ReleaseVersion, RolloutStage, Running, WaitingVersion, without_apps};
use crate::state::replicas::{Placed, Replicas};
use crate::state::volumes::stamp;
use crate::state::work::routes;
use crate::state::work::steps::StepKind;
use crate::state::work::storage::ReservedAddress;
use crate::state::work::workloads::{self, Purpose};
use crate::state::work::{Infrastructure, Receipt, Work};
use crate::state::{Claim, DeploymentIdentity, Progress, Snapshot, covered, covers, environment_address, sealed};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct AppRelease<'run> {
    pub declared: Option<(&'run App, &'run Contents)>,
    pub address: Address,
    pub owner: Address,
    runs: Vec<&'run Run>,
    places: BTreeSet<ComputeTarget>,
    parts: BTreeMap<Address, Request<Infrastructure>>,
    is_awaited: bool,
    runnable: OnceCell<BTreeMap<ComputeTarget, Runnable>>,
}

impl<'run> AppRelease<'run> {
    pub(super) fn new(owner: Address, declared: Option<(&'run App, &'run Contents)>, placed: &'run Placement, planning: &Planning<'_>, graph: &Graph<Infrastructure>, begun: Option<Uuid>) -> Self {
        let runs = placed.processes.iter().filter(|run| Address::from(&run.process.app) == owner).collect();
        let places = placed.on(&owner).0.into_keys().filter(|on| planning.prepares(&on.into())).collect();
        let address = owner.child(Segment::Release);
        let own = graph.iter().filter(|change| change.part_of.as_ref() == Some(&address)).map(|change| (&change.address, change)).collect::<BTreeMap<_, _>>();
        let others = graph.changes().filter(|change| change.address.root() != address.root());
        let is_awaited = others.flat_map(Change::needs).any(|need| *need == address || own.contains_key(need));
        let parts = own.into_values().filter(|change| change.action.is_change());
        let parts = parts.map(|change| (change.address.clone(), Request::planned(change, BTreeMap::new(), begun))).collect();
        Self { declared, address, owner, runs, places, parts, is_awaited, runnable: OnceCell::new() }
    }

    pub(super) fn image(&self, on: &Name) -> Option<&Digest> { self.runnable.get()?.get(&ComputeTarget::Machine(on.clone().into())).map(|image| &image.reference.digest) }

    fn version(&self) -> Result<(&'run App, &'run Contents), DeploymentError> { self.declared.ok_or_else(|| refused(&self.address, "belongs to an app that is no longer declared")) }

    fn running(&self) -> Running {
        let images = || self.runnable.get().into_iter().flatten();
        Running { images: images().map(|(on, image)| (on.clone(), image.reference.digest.clone())).collect(), inputs: images().find_map(|(_, image)| image.inputs.clone()), .. }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Course {
    Stands,
    Resumes,
    Starts,
}

#[derive(derive_more::Deref)]
pub(super) struct Release {
    #[deref]
    pub identity: DeploymentIdentity,
    pub covered: BTreeSet<Address>,
    pub course: Course,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    fn app(&self, name: &Name) -> Result<&AppRelease<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| refused(&Segment::App(name.clone()).into(), "has no part in this release")) }

    // --- [ARTIFACTS]

    pub(super) async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let release = self.app(name)?;
        let ((app, contents), standing) = (release.version()?, self.state.outputs::<Contents>(&release.address).map(|running| &running.images));
        let engines = release.places.iter().filter_map(ComputeTarget::try_as_machine_ref).map(|on| {
            let runtime = self.host(on.name())?.ready()?;
            Ok(Engine { machine: on.name(), docker: &runtime.docker, platform: &runtime.daemon.platform })
        });
        let engines = engines.collect::<Result<Vec<_>, DeploymentError>>()?;
        let declared = match &app.source {
            Source::Image(source) => {
                let reference = &source.reference.reference;
                let standing = self.review.machine().and_then(|_| standing?.values().next()).map(|digest| PinnedImage::new(reference, digest.clone()));
                let recorded = standing.or_else(|| self.released_image(&release.owner, reference));
                Some(recorded.or_else(|| self.artifacts.images.get(reference).cloned()).ok_or_else(|| DockerError::Missing { subject: source.reference.to_string() })?)
            }
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => None,
        };
        let runnable = Box::pin(self.artifacts.builds.acquire(app, declared.as_ref(), engines, &self.engines())).await?;
        let (builds, former) = (&self.artifacts.builds, self.intended.releases.get(app.id.name()));
        let publishing = release.places.iter().filter_map(ComputeTarget::try_as_cluster_ref).map(async |cluster| {
            let on = ComputeTarget::from(cluster.clone());
            let (image, inputs) = match (&declared, former) {
                (Some(image), _) => (image.clone(), None),
                (None, Some(former)) => {
                    let version = ReleaseVersion { release: self.release.revision.id, contents: &former.contents, images: &former.running.images };
                    let published = version.published(&on).ok_or_else(|| refused(&release.address, format!("keeps no image in a registry that {cluster} could take it from")))?;
                    (published, former.running.inputs.clone())
                }
                (None, None) => {
                    let lacking = || refused(&release.address, format!("is built from source, and {cluster} takes its image from a registry. State `registry` in the environment"));
                    self.claimed.repository().ok_or_else(lacking)?;
                    let ready = self.hosts.values().find_map(|host| Some((host.machine.id.name(), host.runtime.get()?)));
                    let (machine, runtime) = ready.ok_or_else(|| refused(&release.address, "is built from source, which takes a machine of this environment that answers"))?;
                    let platforms = self.claimed.platforms(cluster, &self.claimed.state()).await?;
                    let platforms = NEVec::try_from_vec(platforms).unwrap_or_else(|| NEVec::new(runtime.daemon.platform.clone()));
                    let engines = platforms.nonempty_iter().map(|platform| Engine { machine, docker: &runtime.docker, platform }).collect::<NEVec<_>>();
                    Box::pin(builds.image(app, &engines, &self.engines())).await?
                }
            };
            let image = Runnable { inputs, ..Runnable::published(&builds.registry, &image.reference).await? };
            let unmounted = app.processes().find_map(|process| {
                let mut paths = image.config.volumes.iter().flatten().filter(|path| !process.mounts.keys().any(|mount| mount.as_ref() == path.as_str()));
                Some((process.address(), paths.next()?))
            });
            let lost = |path: &String| format!("keeps data at `{path}`, as its image declares, and in {on} that is gone with each copy. Mount a volume there");
            unmounted.map_or(Ok(()), |(process, path)| Err(refused(&process, lost(path))))?;
            Ok::<_, DeploymentError>((on, image))
        });
        let published = DeploymentError::settled::<_, Vec<_>>(publishing).await?;
        drop(release.runnable.set(runnable.into_iter().chain(published).collect()));
        let images = release.running().images;
        if self.review.machine().is_some() && images.iter().any(|(on, digest)| standing.and_then(|standing| standing.get(on)) != Some(digest)) {
            self.claimed.record_images(&release.address, contents.identity, &images).await?;
        }
        Ok(())
    }

    fn engines(&self) -> Engines<'_> {
        let engine = |machine: &Name| self.hosts.get(machine)?.runtime.get().map(|runtime| (&runtime.docker.docker, &runtime.daemon.platform));
        Engines::new(&self.claimed.environment.machines, engine, |machine| self.inventory.platform(machine))
    }

    // --- [PROCESSES]

    pub(super) async fn run_task(&self, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let run = self.placement.run(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let reference = &run.process;
        let release = self.app(reference.app.name())?;
        let on = run.on.running().map(|(on, _)| on).chain(run.on.0.keys()).next().ok_or_else(|| refused(address, "has no machine and no cluster to run on"))?;
        let ((app, contents), claim) = (release.version()?, self.claimed.claim);
        let runtime = async |started: Option<&ComputeTarget>| match started.filter(|place| *place != on) {
            None => Platform::runtime(self, on, claim).await,
            Some(place) => {
                let unreached = |_| refused(address, format!("was started on {place}, which this run did not reach. Bring it back, or look at what the task did and settle its request"));
                Platform::runtime(self, place, claim).await.map_err(unreached)
            }
        };
        let version = async |runtime: &dyn Runtime| self.version(release, runtime, on, reference).await;
        let purpose = async {
            let shares = data_shares(&self.placement.dependencies, &self.placement.resources.instances, address);
            let state = claim.with_current_writers().await?;
            let data = data_identity(&state, shares, |instance| {
                let serving = state.writer_of(instance).map(|server| self.host(server.name())?.ready()).transpose()?;
                Ok(serving.map(|serving| &serving.docker))
            });
            Ok(Purpose::Release { contents: contents.identity, data: data.await? })
        };
        Box::pin(claim.run_task(app, runtime, purpose, version, step)).await
    }

    async fn version(&self, release: &AppRelease<'run>, runtime: &dyn Runtime, on: &ComputeTarget, process: &ProcessReference) -> Result<Version, DeploymentError> {
        let ((_, contents), state, images) = (release.version()?, self.claimed.state(), release.running().images);
        let version = ReleaseVersion { release: self.release.revision.id, contents, images: &images };
        let Supply { version, paths, .. } = Platform::supply(self, &state, runtime, on, process, &version).await?;
        self.record_paths(&process.into(), &on.into(), &paths).await?;
        Ok(version)
    }

    // --- [TRAFFIC]

    pub(super) async fn open_gateway(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let is_new = self.state.entrance(&host.machine.id).is_none() && !self.claimed.environment.preview;
        let recorded = self.claimed.state();
        let accounts = stream::iter(self.leaving().into_iter().filter(|_| is_new)).then(async |former| match self.host(&former).ok().and_then(|former| former.runtime.get()) {
            Some(standing) => ingress::account(&standing.docker, &self.claimed.entrance()).await,
            None => Ok(recorded.ordered_at(&former.into())),
        });
        let account = pin!(accounts.try_filter_map(async |account| Ok(account))).try_next().await?.or_else(|| recorded.ordered_at(&host.machine.id));
        let entered = Box::pin(self.enter(host, account.as_ref())).await;
        let state = self.claimed.claim.current().await?;
        match entered {
            Err(error) if state.may_return(&host.machine.id) && state.serving().next().is_some() => {
                tracing::warn!(machine = %host.machine.id, %error, "its entrance stays out of service, and the others go on");
                Ok(())
            }
            entered => entered,
        }
    }

    pub(super) async fn leave_gateway(&self, name: &Name, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, state) = (self.host(name)?, self.claimed.claim.current().await?);
        if self.leaving().contains(name) {
            return Entrances::new(&self.claimed).retire(&host.ready()?.docker, &host.machine.id, step).await;
        }
        let former = dns::former(self.placement.routes.iter(), &state);
        dns::await_expiry(step, &state, |hostname| former.contains(hostname)).await?;
        let leaving = async || {
            let entrances = Entrances::new(&self.claimed);
            Box::pin(entrances.settle_moves(&former)).await?;
            Box::pin(self.enter(host, None)).await?;
            let is_published = |owner: &Address| match self.readiness(owner) {
                Readiness::Ready => self.routes.contains_key(owner),
                Readiness::Awaiting | Readiness::Refused => self.routes.contains_key(owner) && self.state.work(&owner.child(Segment::Release)).is_some(),
                Readiness::AwaitingRestore(_) | Readiness::Excluded => false,
            };
            let workloads = self.claimed.state().published().map(|(workload, _)| workload).filter(|workload| is_published(&workload.owner())).collect::<BTreeSet<_>>();
            let publishing = entrances.holding(&workloads, async |entrances| {
                self.lead(entrances, &workloads, |state, workload| state.publication(workload).map_or_default(|publication| publication.split.clone())).await?;
                entrances.settle(&workloads).await
            });
            Box::pin(publishing).await
        };
        step.bounded(boxed(leaving)).await?.map(|()| Outputs::default())
    }

    async fn enter(&self, host: &Host<'run>, account: Option<&SecretSlice<u8>>) -> Result<(), DeploymentError> {
        let (id, state) = (&host.machine.id, self.claimed.state());
        let server = self.claimed.server(host.machine, (&*state).into()).await?;
        let reports = self.reports().refreshed([(id.name(), Reported { facts: host.facts(), server: server.as_ref() })]);
        let reserved = |address: Address| state.outputs::<ReservedAddress>(&address)?.details;
        let exposure = self.claimed.connectivity(&self.placement, &state, reports).hosts.host(&id.into()).and_then(|located| self.claimed.exposure(located, host.machine, reserved));
        let exposure = exposure.ok_or_else(|| servers::unsupported(host.machine, "did not report the addresses its routes would answer on"))?;
        let is_relieved = Box::pin(Entrances::new(&self.claimed).open(&host.ready()?.docker, id, exposure, account)).await?;
        let state = self.claimed.claim.current().await?;
        let completed = Box::pin(self.claimed.complete_routes(&self.connectivity(&state), |_| false)).await;
        completed.unwrap_or_else(|error| tracing::warn!(machine = %id, %error, "an entrance does not carry every route yet"));
        let leading = is_relieved.then(|| Box::pin(self.claimed.readmit_entrance(host.machine)));
        let unled = DeploymentError::waited(OptionFuture::from(leading).await.unwrap_or(Ok(())))?;
        unled.into_iter().for_each(|reason| tracing::warn!(machine = %id, %reason, "visitors are not led to its entrance everywhere yet"));
        Ok(())
    }

    async fn lead(&self, entrances: &Entrances<'_>, workloads: &BTreeSet<Address>, next: impl Fn(&Snapshot, &Address) -> BTreeMap<Revision, routes::Version>) -> Result<(), DeploymentError> {
        let leading = entrances.holding(workloads, async |entrances| {
            let state = entrances.state();
            let splits = workloads.iter().map(|workload| (workload.clone(), next(&state, workload))).collect();
            entrances.publish_recorded(&splits, &self.connectivity(&state)).await
        });
        Box::pin(leading).await
    }

    // --- [CONTAINERS]

    pub(super) async fn bound_container(&self, owner: &Address, step: &Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let placed = self.hosts.values().find_map(|host| Some((host, host.containers.iter().find(|container| Address::from(&container.id) == *owner)?)));
        let (host, declared) = placed.ok_or_else(|| refused(owner, "is no longer declared"))?;
        let docker = &host.ready()?.docker;
        let inputs = self.supplied(&host.machine.id, &Probe::Container(docker), &self.claimed.values().container(declared), None).await?;
        let withdraw = async |leaving: &[Container]| {
            if self.state.publication(owner).is_none() {
                return Ok::<_, DeploymentError>(());
            }
            let vacant = |state: &Snapshot, _: &Address| {
                let split = state.publication(owner).into_iter().flat_map(|publication| &publication.split);
                split.map(|(revision, version)| (*revision, routes::Version { backends: BTreeMap::new(), ..version.clone() })).collect()
            };
            self.lead(&Entrances::new(&self.claimed), &BTreeSet::from([owner.clone()]), vacant).await?;
            join_all(leaving.iter().map(|container| docker.drain_as_recorded(container, Duration::MAX))).await;
            Ok(())
        };
        Claimed::new(&self.services(host, Vec::new())?, self.claimed.claim).container(declared, inputs, step, withdraw).await
    }

    pub(super) async fn publish_container(&self, owner: &Address, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        step.admit().await?;
        let (before, is_routed) = (self.claimed.state(), self.placement.is_routed(owner));
        let locating = self.placement.container(owner).filter(|_| is_routed).map(async |container| {
            let running = self.host(container.on.name())?.ready()?.docker.container(&self.claimed.project.container_name(container.id.name())).await?;
            Ok::<_, DeploymentError>(running.map(|running| (running.id, ComputeTarget::from(container.on.clone()))))
        });
        let backends = OptionFuture::from(locating).await.transpose()?.flatten().into_iter().collect::<BTreeMap<_, _>>();
        (!is_routed || !backends.is_empty()).ok_or_else(|| refused(owner, "has no ready copy to answer for its routes"))?;
        let version = |state: &Snapshot, _: &Address| {
            let known = state.publication(owner).into_iter().flat_map(|publication| &publication.split).find(|(_, version)| version.backends == backends);
            let revision = known.map_or(self.release.revision, |(revision, _)| *revision);
            let version = || routes::Version { weight: NonZero::<u32>::MIN, backends: backends.clone(), routes: self.claimed.answerable(state, self.placement.routes_to(owner)) };
            is_routed.then(|| (revision, version())).into_iter().collect()
        };
        let (entrances, workloads) = (Entrances::new(&self.claimed), BTreeSet::from([owner.clone()]));
        self.lead(&entrances, &workloads, version).await?;
        Box::pin(self.claimed.hand_over(self, &before, owner)).await;
        entrances.settle(&workloads).await
    }

    pub(super) async fn restore_container(&self, owner: &Address) -> Result<(), DeploymentError> {
        let placed = self.placement.container(owner).and_then(|container| Some((container, &self.hosts.get(container.on.name())?.runtime.get()?.recovery)));
        let Some((container, docker)) = placed else { return Ok(()) };
        let renewed = async |containers: &BTreeSet<String>| {
            let asking = containers.iter().map(async |id| Ok(docker.current(id).await?.map(|current| (id.clone(), current.id))));
            DeploymentError::settled::<_, Vec<_>>(asking).await.map(|current| current.into_iter().flatten().collect::<BTreeMap<_, _>>())
        };
        let recorded = self.state.outputs::<workloads::Container>(owner).into_iter().flat_map(|containers| containers.values()).flat_map(BTreeMap::values).cloned().collect::<BTreeSet<_>>();
        let former = renewed(&recorded).await?.into_values().chain(recorded).collect::<BTreeSet<_>>();
        let is_former = |split: &&BTreeMap<_, routes::Version>| split.values().flat_map(|version| version.backends.keys()).all(|identity| former.contains(identity));
        let split = self.state.publication(owner).and_then(|publication| iter::chain([&publication.split], &publication.former).find(is_former));

        let entrances = Entrances::new(&self.claimed);
        let restoring = entrances.holding([owner], async |entrances| {
            let is_moved = |publication: &&routes::Publication| publication.is_switching() || split != Some(&publication.split);
            let moved = entrances.state().publication(owner).filter(is_moved).map(|_| owner.clone()).into_iter().collect();
            Box::pin(entrances.restore(&moved)).await?;
            docker.settle(&self.claimed.project.container_name(container.id.name()), Handover::RollBack).await?;
            let renewed = renewed(&former).await?;
            let current = |(identity, place): (&String, &ComputeTarget)| (renewed.get(identity).unwrap_or(identity).clone(), place.clone());
            let returned = |version: &routes::Version| routes::Version { backends: version.backends.iter().map(current).collect(), ..version.clone() };
            let returning = split.iter().map(|_| owner.clone()).collect();
            self.lead(entrances, &returning, |_, _| split.into_iter().flatten().map(|(revision, version)| (*revision, returned(version))).collect()).await
        });
        Box::pin(restoring).await
    }

    pub(super) async fn finish_containers(&self, name: &Name) -> Result<(), DeploymentError> {
        let (host, project) = (self.host(name)?, &self.claimed.project);
        let docker = &host.ready()?.docker;
        let settling = host.containers.iter().map(async |container| Ok(docker.settle(&project.container_name(container.id.name()), Handover::Complete).await?));
        DeploymentError::settled::<(), ()>(settling).await?;
        if self.unclaimed(name).is_empty() {
            return Ok(());
        }
        let state = self.claimed.state();
        let kept = self.state.kept_units(project, &self.read_exchange().await.awaited(), &self.placement.dependencies).into_iter().chain(state.services.pooler_units(project, |_| true)).collect();
        let services = Services { kept: &kept, ..self.services(host, self.requests(host))? };
        let operations = services.operations(self.claimed.claim.into(), &docker.observe().await?, &BTreeSet::new(), |_| false).await?;
        docker.apply(operations.plan.split_removals().1).await?;
        Ok(())
    }

    pub(super) async fn discard(&self, name: &Name) -> Result<(), DeploymentError> {
        let (renames, current) = (self.renames(), self.apps.values().filter_map(|app| app.image(name)).cloned().collect());
        let jobs = Box::pin(self.claimed.open_jobs(&self.claimed.state(), self.claimed.claim.into())).await;
        let owns = |owner: &Segment| self.includes(&renames.current(&owner.clone().into()));
        self.claimed.state().discard_unused(name, &self.host(name)?.ready()?.docker, &jobs, owns, current, self.is_whole()).await
    }

    // --- [COMMITS]

    pub(super) async fn release_app(&self, name: &Name, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let app = Id::<{ Kind::App }>::from(name.clone());
        let takeover = Takeover { claimed: self.claimed, platform: self, app: &app };
        if step.request.withdrawal() == Some(&Withdrawal::Superseded) {
            return Box::pin(takeover.resume(step)).await;
        }
        let release = self.app(name)?;
        step.admit().await?;
        let registering = release.runs.iter().filter(|run| run.trigger.is_deferred()).map(async |run| {
            let address = Address::from(&run.process);
            let registering = async {
                let on = run.on.machines().next().ok_or_else(|| refused(&address, "has no machine to run on"))?;
                let runtime = Platform::docker_runtime(self, on, self.claimed.claim)?;
                runtime.deferred(&self.version(release, &runtime, &on.clone().into(), &run.process).await?)
            };
            registering.await.map(|registration| (address.clone(), registration)).map_err(|error| error.at(address.clone()))
        });
        step.keep_secrets(Contents::into_secrets(DeploymentError::settled(registering).await?)).await?;
        self.reserve(release).await?;
        let (first, open) = (self.stage(release), step.request.receipt_of::<Contents>().cloned());
        let resumed = open.is_some();
        let stage = if let Some(open) = open { open.renewed(first) } else { first };
        step.submit(stage.clone()).await?;
        let starting = stage.parts.iter().filter(|(part, request)| part.kind() == Kind::Process && request.action != Action::Remove);
        starting.for_each(|(part, request)| self.claimed.run.progressed(progress::Progress::Change { address: part.clone(), phase: Phase::Started { request: request.id, resumed } }));
        (stage.strategy.is_gradual() && !release.is_awaited).then(|| step.patience = Some(Duration::ZERO));
        let released = Box::pin(takeover.proceed(stage, step)).await;
        let machines = release.places.iter().filter_map(|on| self.hosts.get_key_value(on.try_as_machine_ref()?.name()));
        let stamped = join_all(machines.filter_map(|(on, host)| Some(stamp(self.claimed.claim, &host.runtime.get()?.docker, Some(on))))).await;
        let (outputs, ()) = both(released, DeploymentError::collected(stamped))?;
        let (before, owner) = (self.claimed.state(), &release.owner);
        let left = before.published().map(|(workload, _)| workload).filter(|workload| release.declared.is_none() && owner.contains(workload)).collect::<BTreeSet<_>>();
        if !left.is_empty() {
            self.lead(&Entrances::new(&self.claimed), &left, |_, _| BTreeMap::new()).await?;
            Box::pin(self.claimed.hand_over(self, &before, owner)).await;
        }
        Ok(outputs)
    }

    pub(super) fn waiting_releases(&self) -> BTreeMap<Address, WaitingVersion> {
        let waiting = self.apps.values().filter(|release| self.review.decides_versions() && self.missing.contains_key(&release.owner) && release.runnable.get().is_some());
        let waiting = waiting.filter_map(|release| {
            let (owner, (_, contents)) = (&release.owner, release.declared?);
            let stage = RolloutStage { parts: BTreeMap::new(), placed: BTreeMap::new(), former: BTreeMap::new(), ..self.stage(release) };
            let (work, receipt) = (Work::from(contents.clone()), Receipt::from(stage));
            let known = self.state.waiting.get(owner).map(|former| &former.request).filter(|former| former.work == work && former.receipt.as_ref() == Some(&receipt));
            let request = known.cloned().unwrap_or_else(|| {
                let basis = self.state.record(&release.address).and_then(Record::basis);
                Request { release: Some(self.release.revision.id), basis, receipt: Some(receipt), ..Request::new(Action::Update, work) }
            });
            let placed = release.runs.iter().map(|run| (run.address(), run.on.occupied()));
            Some((owner.clone(), WaitingVersion { request, placed: placed.collect(), imports: self.grants.imported(owner), refused: None }))
        });
        waiting.collect()
    }

    pub(super) fn settle_waiting(&self, state: &mut Snapshot, execution: &Execution<Infrastructure>, next: BTreeMap<Address, WaitingVersion>) {
        let is_not_ready = |error: &DockerError| matches!(error, DockerError::NotReady { reason, .. } if *reason != NotReady::Abandoned);
        let is_refusal = |error: &DeploymentError| error.causes().any(|cause| !cause.class().is_transient() || cause.find().is_some_and(is_not_ready));
        let refused = execution.failures().filter_map(|(address, error)| match address.segments() {
            [app @ Segment::App(_), Segment::Artifacts | Segment::Ingress | Segment::Process(_) | Segment::Release] if is_refusal(error) =>
                Some((Address::from(app.clone()), [(address.clone(), error.to_string())])),
            _ => None,
        });
        let (at, mut refused) = (Timestamp::now(), grouped::<_, _, BTreeMap<_, _>>(refused));
        let (claim, decides, waiting) = (self.claimed.claim, self.review.decides_versions(), take(&mut state.waiting));
        let identity = |contents: &Contents| contents.identity;
        let left = waiting.into_iter().filter_map(|(app, version)| {
            let (awaited, is_missing) = (version.request.work_of().map(identity), self.missing.contains_key(&app));
            let attempted = app.root().try_as_app_ref().filter(|_| !is_missing).and_then(|name| self.apps.get(name)?.declared).map(|(_, contents)| identity(contents));
            let is_ended = || !(is_missing || self.refusals.of(&app).is_some() || execution.unfinished.keys().any(|address| app.contains(address)));
            let is_released = state.work_of(&app.child(Segment::Release)).map(identity) == awaited;
            let is_over = is_released || decides && attempted.map_or_else(is_ended, |attempted| Some(attempted) != awaited);
            let former = version.refused.filter(|_| !decides || attempted.is_none());
            let refused = refused.remove(&app).map(|reasons| RefusedStart { at, reasons }).filter(|_| attempted == awaited).or(former);
            (!(is_over && covers(&self.release.covered, &app) && claim.writes(&app))).then(|| (app, WaitingVersion { refused, ..version }))
        });
        state.waiting = left.chain(next.into_iter().filter(|(app, _)| claim.writes(app))).collect();
    }

    fn stage(&self, release: &AppRelease<'run>) -> RolloutStage {
        let (state, now) = (self.claimed.state(), Timestamp::now());
        let declared = release.declared.and_then(|(_, contents)| contents.strategy()).cloned().unwrap_or_default();
        let is_stepwise = !self.claimed.environment.preview && self.review.decides_versions() && self.release.restores.is_none();
        let strategy = if is_stepwise { declared } else { Strategy { surge: declared.surge, ..Strategy::default() } };
        let placed = release.runs.iter().filter(|run| !run.trigger.is_task()).map(|run| {
            let process = run.address();
            let copies = self.placement.desired(&process);
            let recorded = state.replicas.get(&process).map(|replicas| replicas.desired).filter(|desired| desired.copies == copies);
            let desired = recorded.unwrap_or(Desired { copies, since: now, cause: Cause::Declared });
            (process, Placed { desired, places: run.on.occupied() })
        });
        let left = state.replicas.keys().filter(|process| release.declared.is_none() && release.owner.contains(process));
        let left = left.map(|process| (process.clone(), Placed { desired: Desired { copies: 0, since: now, cause: Cause::Declared }, places: BTreeMap::new() }));
        let placed = placed.chain(left).collect::<BTreeMap<_, _>>();
        let is_standing = |on: &ComputeTarget| match on {
            ComputeTarget::Machine(id) => self.claimed.find::<Machine>(id).is_some_and(|machine| state.target(machine).accepts_work()),
            ComputeTarget::Cluster(id) => self.claimed.find::<Cluster>(id).is_some(),
        };
        let former = placed.iter().filter_map(|(process, next)| {
            let Replicas { desired, places, .. } = state.replicas.get(process).filter(|replicas| !replicas.places.is_empty() && !next.places.is_empty())?;
            let is_clustered = places.keys().chain(next.places.keys()).any(|on| matches!(on, ComputeTarget::Cluster(_)));
            let is_moved = is_clustered && places.keys().all(|on| !next.places.contains_key(on) && is_standing(on));
            is_moved.then(|| (process.clone(), Placed { desired: *desired, places: places.clone() }))
        });
        let former = former.collect();
        RolloutStage { strategy, running: release.running(), parts: release.parts.clone(), placed, former, .. }
    }

    async fn reserve(&self, release: &AppRelease<'run>) -> Result<(), DeploymentError> {
        let Some((_, contents)) = release.declared else { return Ok(()) };
        let (state, images) = (self.claimed.state(), release.running().images);
        let version = ReleaseVersion { release: self.release.revision.id, contents, images: &images };
        let stores = |on: &ComputeTarget| release.runnable.get().and_then(|images| images.get(on)).is_some_and(|image| image.config.volumes.iter().flatten().next().is_some());
        let runs = release.runs.iter().filter(|run| !run.trigger.is_task()).flat_map(|run| run.on.occupied().into_iter().map(move |(on, copies)| (run, on, copies)));
        let reserving = runs.filter(|(_, on, _)| stores(on)).map(async |(run, on, copies)| {
            let runtime = Platform::runtime(self, &on, self.claimed.claim).await?;
            let present = state.replicas_of(run.address()).present().filter(|member| member.on == on).map(|member| member.copies.count()).sum::<usize>();
            let Supply { version, .. } = Platform::supply(self, &state, &*runtime, &on, &run.process, &version).await?;
            runtime.reserve(&version, present + copies).await
        });
        DeploymentError::settled(reserving).await
    }
}

impl Deployment<'_> {
    pub(super) fn release(&self, planning: &Planning<'_>, plan: &Plan, graph: &Graph<Infrastructure>) -> Result<Release, DeploymentError> {
        let (planner, state, releases) = (&self.assignment.planner, planning.state, &planning.state.releases);
        let (review, fingerprint) = (planner.review, self.fingerprint(planning.inventory, state)?);
        let covered = match review.extent {
            Extent::Rotation(..) => planner.selecting().into_iter().flatten().collect(),
            Extent::Machine(_) | Extent::Recovery(_) => planner.apps.iter().map(Address::from).collect(),
            Extent::Apps(_) if plan.awaiting_restore.is_empty() => covered(&planner.apps),
            Extent::Apps(_) => planning.deployed().map(|app| Address::from(&app.id)).filter(|owner| !matches!(planning.readiness(owner), Readiness::AwaitingRestore(_))).collect(),
        };

        let is_open = |address: &Address| state.open(address).is_some();
        let has_work = graph.iter().any(|change| change.action.is_change() || change.action == Action::Check && change.recorded && (change.basis.is_none() || is_open(&change.address)));
        let is_repairing = |(app, record): (Id<{ Kind::App }>, &Record<Infrastructure>)| {
            let app = Address::from(&app);
            review.is_repair() && record.open().is_some() && self.refusals.of(&app).is_none() && !planner.left_alone.contains(&app)
        };

        let is_same = |release: &&DeploymentIdentity| release.fingerprint == fingerprint;
        let (source, restores) = (planner.intended.provenance.commit, planner.intended.provenance.restores());
        let standing = match review.revision().map(|revision| releases.progress(revision)) {
            Some(Progress::Applied(completion)) if graph.changes().next().is_none() && !state.apps().any(is_repairing) => Some(&completion.release),
            Some(Progress::Unstarted) if source.is_none() && restores.is_none() && !has_work && !state.is_stopped() && releases.unsettled(&self.basis.scope).is_none() =>
                releases.resumed(&covered).filter(is_same),
            Some(Progress::Applied(_) | Progress::Pending | Progress::Unstarted) | None => None,
        };
        let is_resumed = |release: &&DeploymentIdentity| {
            (release.reviewed.is_none() || release.delivery().is_some() || !has_work && matches!(releases.progress(release.revision), Progress::Applied(_)))
                && is_same(release)
                && source.is_none_or(|source| release.source == Some(source))
                && restores.is_none_or(|restores| release.restores == Some(restores))
        };
        let current = match review.revision() {
            Some(revision) => releases.find(revision.id).filter(|release| release.revision == revision),
            None => releases.resumed(&covered).filter(is_resumed),
        };
        let (course, identity) = match (standing.filter(|_| !planner.grants.is_used()), current) {
            (Some(standing), _) => (Course::Stands, standing.clone()),
            (None, Some(current)) => (if restores.is_some() || has_work { Course::Starts } else { Course::Resumes }, current.clone()),
            (None, None) => {
                let started = Revision::new(planner.run.started);
                let started = planner.run.attempt.as_ref().map_or(started, |attempt| Revision { id: attempt.release, ..started });
                let reviewed = review.saved().map(Executable::review_basis).transpose()?;
                (Course::Starts, DeploymentIdentity { revision: review.revision().unwrap_or(started), fingerprint, source, restores, reviewed })
            }
        };
        Ok(Release { identity, covered, course })
    }

    pub(super) async fn begin(&self, claim: &Claim, Release { identity, covered, course }: &Release) -> Result<(), DeploymentError> {
        let Assignment { planner, placement, contents, .. } = &self.assignment;
        let (review, restores) = (planner.review, planner.intended.provenance.restores());
        let is_written = |owner: &Address| self.basis.scope.writes(owner);
        let is_taken = |address: &Address| is_written(address) && self.refusals.of(address).is_none();
        let goes_back = |owner: &Address| owner.root().try_as_app_ref().is_some_and(|app| planner.returned(app).is_some());
        let beginning = claim.try_update(|state| {
            if is_written(&environment_address()) && review.restates() {
                state.keep_key(&self.key);
                state.declare(planner.environment, planner.is_whole())?;
            }
            match &planner.intended.staying {
                Some(staying) => state.keep(staying, is_written),
                None => state.yielding.retain(|owner, _| !(is_written(owner) && goes_back(owner))),
            }
            if *course == Course::Starts && !covered.is_empty() && review.opens_release(state) {
                state.releases.begin(identity, covered)?;
                state.rollback_hold = restores.map(|_| identity.revision.id).or(state.rollback_hold);
            }
            state.guard(&Protections::from(&planner.view), is_written);
            if let Some(recovered) = &self.assignment.artifacts.recovered {
                for (name, instance) in recovered.services.instances.iter().filter(|(name, instance)| is_taken(&instance.address(name))) {
                    let Entry::Vacant(entry) = state.services.instances.entry(name.clone()) else { continue };
                    entry.insert(instance.clone());
                    state.volumes.adopt(recovered.service_volumes(name).filter(|volume| is_taken(&volume.owner())));
                }
                state.archive_owners.extend(recovered.archive_owners.iter().filter(|(owner, _)| is_taken(owner)).map(|(owner, original)| (owner.clone(), original.clone())));
            }
            let placed = placement.resources.instances.iter().filter(|instance| is_taken(&instance.address()));
            state.services.place(placed.clone());
            placed.for_each(|instance| state.services.leave(instance));
            let is_renewed = |(app, contents): (&Name, &Contents)| {
                let app = Address::from(Segment::App(app.clone()));
                !state.waiting.contains_key(&app) && state.work_of::<Contents>(&app.child(Segment::Release)).is_some_and(|running| running != contents)
            };
            if !(review.is_repair() && contents.iter().any(is_renewed)) {
                claim.begin(identity.revision.id, review.saved().and(identity.reviewed.as_ref()).map(|review| review.fingerprint));
            }
            Ok(())
        });
        beginning.await
    }

    fn fingerprint(&self, inventory: &Inventory, state: &Snapshot) -> Result<Fingerprint, serde_json::Error> {
        let Assignment { planner, placement, contents, works, .. } = &self.assignment;
        let (document, mut settings) = (planner.document, without_apps(planner.environment, |_| true));
        settings.secrets.state = None;
        settings.secrets.exchange = None;
        let servers = placement.resources.instances.iter().map(|instance| {
            let image = state.service_image(instance).map(|image| crate::containers::pinned(&image).reference.whole());
            (instance.name(), &instance.hosting, image, inventory.managed.get(instance.name()).map(|change| &change.configuration))
        });
        let beside = placement.processes.iter().map(|run| run.process.app.name()).filter(|app| !contents.contains_key(*app)).unique();
        let beside = beside.filter_map(|app| Some((app, state.work_of::<Contents>(&StepKind::Release(app).into())?)));
        let identities = beside.chain(contents).map(|(app, contents)| (app, (contents.identity, &contents.credentials, &contents.imports)));
        let standalone = works.iter().filter(|(address, _)| matches!(StepKind::of(address), Some(StepKind::Container(_) | StepKind::Daemon(_))));
        let standalone = standalone.filter_map(|(address, work)| Some((address, if planner.includes(&placement.selection, address) { work } else { state.work(address)? })));
        let definition = (&document.schema, &document.backend, &document.hosted, &document.mesh, &document.telemetry, settings);
        let images = self.assignment.artifacts.images.iter().map(|(reference, image)| (reference.to_string(), &image.digest)).collect::<BTreeMap<_, _>>();
        let programs = (servers.collect_vec(), identities.collect::<BTreeMap<_, _>>(), standalone.collect::<BTreeMap<_, _>>());
        sealed(&self.key, &(definition, &placement.entrances, self.assignment.artifacts.schemas.digests(), images, programs, planner.repository()))
    }
}

impl Snapshot {
    pub(super) fn declare(&mut self, current: &Environment, is_whole: bool) -> Result<(), StateFailure> {
        self.leave_store(current)?;
        let mut declared = self.declaration(current);
        if !is_whole {
            (declared.containers, declared.daemons) = self.declared.take().map_or_default(|former| (former.containers, former.daemons));
        }
        self.declared = Some(Box::new(declared));
        Ok(())
    }
}
