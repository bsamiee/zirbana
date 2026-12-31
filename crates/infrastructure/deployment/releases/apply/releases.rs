use core::mem::take;
use core::pin::pin;
use core::time::Duration;
use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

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
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::Container;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{DockerError, NotReady, ProjectClient};
use zirbana_placement::resources::Run;
use zirbana_provisioning::execution::{Execution, Step};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Withdrawal;
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resource;
use zirbana_registry::PinnedImage;
use zirbana_rollouts::autoscaling::{Cause, Desired};
use zirbana_rollouts::rollout::Strategy;
use zirbana_state::records::Revision;

use super::Deploying;
use super::hosts::Host;
use crate::DeploymentError;
use crate::application::builders::{Engine, Engines};
use crate::application::image::Runnable;
use crate::application::task::{data_identity, data_shares};
use crate::application::{Platform, Runtime, Supply, Version};
use crate::errors::{both, refused};
use crate::host::boxed;
use crate::host::progress::{Phase, Progress};
use crate::machines::servers;
use crate::network::connectivity::hosts::Reported;
use crate::network::ingress::{self, Entrances, dns};
use crate::plan::graph::{Planning, Readiness};
use crate::releases::rollouts::Takeover;
use crate::state::release::{BuildInputs, Contents, RefusedStart, ReleaseVersion, RolloutStage, Running, WaitingVersion};
use crate::state::replicas::{Placed, Replicas};
use crate::state::volumes::stamp;
use crate::state::work::registration::Registration;
use crate::state::work::routes;
use crate::state::work::storage::ReservedAddress;
use crate::state::work::workloads::{self, Purpose};
use crate::state::work::{Infrastructure, Receipt, Work};
use crate::state::{Snapshot, covers};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct AppRelease<'run> {
    pub declared: Option<(&'run App, &'run Contents)>,
    pub address: Address,
    pub owner: Address,
    places: BTreeSet<ComputeTarget>,
    parts: BTreeMap<Address, Request<Infrastructure>>,
    is_awaited: bool,
    runnable: OnceCell<BTreeMap<ComputeTarget, Runnable>>,
}

impl<'run> AppRelease<'run> {
    pub(super) fn new(owner: Address, declared: Option<(&'run App, &'run Contents)>, planning: &Planning<'_>, graph: &Graph<Infrastructure>, release: Option<Uuid>) -> Self {
        let places = planning.placement.on(&owner).0.into_keys().filter(|on| planning.prepares(&on.into())).collect();
        let address = owner.child(Segment::Release);
        let own = graph.iter().filter(|change| change.part_of.as_ref() == Some(&address)).map(|change| (&change.address, change)).collect::<BTreeMap<_, _>>();
        let others = graph.changes().filter(|change| change.address.root() != address.root());
        let is_awaited = others.flat_map(Change::needs).any(|need| *need == address || own.contains_key(need));
        let parts = own.into_values().filter(|change| change.action.is_change());
        let parts = parts.map(|change| (change.address.clone(), Request::planned(change, BTreeMap::new(), release))).collect();
        Self { declared, address, owner, places, parts, is_awaited, runnable: OnceCell::new() }
    }

    fn version(&self) -> Result<(&'run App, &'run Contents), DeploymentError> { self.declared.ok_or_else(|| refused(&self.address, "belongs to an app that is no longer declared")) }

    // --- [IMAGES]

    fn running(&self) -> Running {
        let images = || self.runnable.get().into_iter().flatten();
        Running { images: images().map(|(on, image)| (on.clone(), image.reference.digest.clone())).collect(), inputs: images().find_map(|(_, image)| image.inputs.clone()), .. }
    }

    pub(super) fn image(&self, on: &Name) -> Option<&Digest> { self.runnable.get()?.get(&ComputeTarget::Machine(on.clone().into())).map(|image| &image.reference.digest) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    fn app(&self, name: &Name) -> Result<&AppRelease<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| refused(&Segment::App(name.clone()).into(), "has no part in this release")) }

    fn runs(&self, release: &AppRelease<'run>) -> impl Iterator<Item = &'run Run> {
        self.deployment.assignment.placement.processes.iter().filter(|run| Address::from(&run.process.app) == release.owner)
    }

    // --- [ARTIFACTS]

    fn engines(&self) -> Engines<'_> {
        let engine = |machine: &Name| self.hosts.get(machine)?.runtime.get().map(|runtime| (&runtime.docker.docker, &runtime.daemon.platform));
        Engines::new(&self.claimed.environment.machines, engine, |machine| self.inventory.platform(machine))
    }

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
                Some(recorded.or_else(|| self.deployment.artifacts.images.get(reference).cloned()).ok_or_else(|| DockerError::Missing { subject: source.reference.to_string() })?)
            }
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => None,
        };
        let acquired = Box::pin(self.deployment.artifacts.builds.acquire(app, declared.as_ref(), engines, &self.engines())).await;
        let (runnable, failed): (BTreeMap<_, _>, Vec<_>) = acquired.into_iter().partition_result();
        DeploymentError::all(failed)?;
        let published = Box::pin(self.cluster_images(release, (app, declared.as_ref()))).await?;
        drop(release.runnable.set(runnable.into_iter().chain(published).collect()));
        let images = release.running().images;
        if self.review.machine().is_some() && images.iter().any(|(on, digest)| standing.and_then(|standing| standing.get(on)) != Some(digest)) {
            self.claimed.record_images(&release.address, contents.identity, &images).await?;
        }
        Ok(())
    }

    async fn cluster_images(&self, release: &AppRelease<'run>, (app, declared): (&'run App, Option<&PinnedImage>)) -> Result<Vec<(ComputeTarget, Runnable)>, DeploymentError> {
        let (builds, former) = (&self.deployment.artifacts.builds, self.intended.releases.get(app.id.name()));
        let publishing = release.places.iter().filter_map(ComputeTarget::try_as_cluster_ref).map(async |cluster| {
            let on = ComputeTarget::from(cluster.clone());
            let (image, inputs) = match (declared, former) {
                (Some(image), _) => (image.clone(), None),
                (None, Some(former)) => {
                    let version = ReleaseVersion { release: self.release.revision.id, contents: &former.contents, images: &former.running.images };
                    let published = version.published(&on).ok_or_else(|| refused(&release.address, format!("keeps no image in a registry that {cluster} could take it from")))?;
                    (published, former.running.inputs.clone())
                }
                (None, None) => Box::pin(self.built(release, app, cluster)).await?,
            };
            Ok::<_, DeploymentError>((on, Runnable { inputs, ..Runnable::published(&builds.registry, &image.reference).await? }))
        });
        let published = DeploymentError::settled::<_, Vec<_>>(publishing).await?;
        let unmounted = published.iter().cartesian_product(app.processes().collect_vec()).find_map(|((on, image), (name, process))| {
            let mut paths = image.config.volumes.iter().flatten().filter(|path| !process.mounts.keys().any(|mount| mount.as_ref() == path.as_str()));
            Some((name, on, paths.next()?))
        });
        let refuse = |(name, on, path): (&Name, &ComputeTarget, &String)| {
            let process = Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() });
            refused(&process, format!("keeps data at `{path}`, as its image declares, and in {on} that is gone with each copy. Mount a volume there"))
        };
        unmounted.map(refuse).map_or(Ok(()), Err)?;
        Ok(published)
    }

    async fn built(&self, release: &AppRelease<'run>, app: &App, cluster: &Id<{ Kind::Cluster }>) -> Result<(PinnedImage, Option<BuildInputs>), DeploymentError> {
        let builds = &self.deployment.artifacts.builds;
        self.claimed.repository().ok_or_else(|| refused(&release.address, format!("is built from source, and {cluster} takes its image from a registry. State `registry` in the environment")))?;
        let ready = self.hosts.values().find_map(|host| Some((host.machine.id.name(), host.runtime.get()?)));
        let (machine, runtime) = ready.ok_or_else(|| refused(&release.address, "is built from source, which takes a machine of this environment that answers"))?;
        let platforms = self.claimed.platforms(cluster, &self.claimed.state()).await?;
        let platforms = NEVec::try_from_vec(platforms).unwrap_or_else(|| NEVec::new(runtime.daemon.platform.clone()));
        let engines = platforms.nonempty_iter().map(|platform| Engine { machine, docker: &runtime.docker, platform }).collect::<NEVec<_>>();
        Box::pin(builds.image(app, &engines, &self.engines())).await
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
            let placed = self.runs(release).map(|run| (run.address(), run.on.occupied()));
            Some((owner.clone(), WaitingVersion { request, placed: placed.collect(), imports: self.grants.imported(owner), refused: None }))
        });
        waiting.collect()
    }

    pub(super) fn settle_waiting(&self, state: &mut Snapshot, execution: &Execution<Infrastructure, DeploymentError>, next: BTreeMap<Address, WaitingVersion>) {
        let (claim, decides, mut refused, waiting) = (self.claimed.claim, self.review.decides_versions(), refused_starts(execution), take(&mut state.waiting));
        let identity = |contents: &Contents| contents.identity;
        let left = waiting.into_iter().filter_map(|(app, version)| {
            let (awaited, is_missing) = (version.request.work_of().map(identity), self.missing.contains_key(&app));
            let attempted = app.root().try_as_app_ref().filter(|_| !is_missing).and_then(|name| self.apps.get(name)?.declared).map(|(_, contents)| identity(contents));
            let is_ended = || !(is_missing || self.refusals.of(&app).is_some() || execution.unfinished.keys().any(|address| app.contains(address)));
            let is_released = state.work_of(&app.child(Segment::Release)).map(identity) == awaited;
            let is_over = is_released || decides && attempted.map_or_else(is_ended, |attempted| Some(attempted) != awaited);
            let former = version.refused.filter(|_| !decides || attempted.is_none());
            let refused = refused.remove(&app).filter(|_| attempted == awaited).or(former);
            (!(is_over && covers(&self.release.covered, &app) && claim.writes(&app))).then(|| (app, WaitingVersion { refused, ..version }))
        });
        state.waiting = left.chain(next.into_iter().filter(|(app, _)| claim.writes(app))).collect();
    }

    // --- [PROCESSES]

    async fn version(&self, release: &AppRelease<'run>, runtime: &dyn Runtime, on: &ComputeTarget, process: &ProcessReference) -> Result<Version, DeploymentError> {
        let ((_, contents), state, images) = (release.version()?, self.claimed.state(), release.running().images);
        let version = ReleaseVersion { release: self.release.revision.id, contents, images: &images };
        let Supply { version, paths, .. } = Platform::supply(self, &state, runtime, on, process, &version).await?;
        self.record_paths(&process.into(), &on.into(), &paths).await?;
        Ok(version)
    }

    async fn register(&self, release: &AppRelease<'run>, Run { process, on, .. }: &Run) -> Result<Registration, DeploymentError> {
        let on = on.machines().next().ok_or_else(|| refused(&process.into(), "has no machine to run on"))?;
        let runtime = Platform::docker_runtime(self, on, self.claimed.claim)?;
        runtime.deferred(&self.version(release, &runtime, &on.clone().into(), process).await?)
    }

    pub(super) async fn run_task(&self, reference: &ProcessReference, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let run = self.placement.run(address).ok_or_else(|| refused(address, "is no longer declared"))?;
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

    async fn enter(&self, host: &Host<'run>, account: Option<&SecretSlice<u8>>) -> Result<(), DeploymentError> {
        let (id, state) = (&host.machine.id, self.claimed.state());
        let server = self.claimed.server(host.machine, (&*state).into()).await?;
        let reported = Reported { facts: host.facts(), server: server.as_ref() };
        let reserved = |address: Address| state.outputs::<ReservedAddress>(&address)?.details;
        let exposure = self.connectivity(&state).hosts.host(&id.into()).and_then(|located| self.claimed.exposure(located, host.machine, reported, reserved));
        let exposure = exposure.ok_or_else(|| servers::unsupported(host.machine, "did not report the addresses its routes would answer on"))?;
        let is_relieved = Box::pin(Entrances::new(&self.claimed).open(&host.ready()?.docker, id, exposure, account)).await?;
        let state = self.claimed.claim.current().await?;
        let completed = Box::pin(self.claimed.complete_routes(&self.connectivity(&state))).await;
        completed.unwrap_or_else(|error| tracing::warn!(machine = %id, %error, "an entrance does not carry every route yet"));
        let leading = is_relieved.then(|| Box::pin(self.claimed.readmit_entrance(host.machine)));
        let unled = DeploymentError::waited(OptionFuture::from(leading).await.unwrap_or(Ok(())))?;
        unled.into_iter().for_each(|reason| tracing::warn!(machine = %id, %reason, "visitors are not led to its entrance everywhere yet"));
        Ok(())
    }

    pub(super) async fn leave_gateway(&self, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, state) = (self.host(name)?, self.claimed.claim.current().await?);
        if self.leaving().contains(name) {
            return Entrances::new(&self.claimed).retire(&host.ready()?.docker, &host.machine.id, step).await;
        }
        let former = dns::former(self.placement.routes.iter(), &state);
        dns::await_expiry(step, &state, |hostname| former.contains(hostname)).await?;
        step.bounded(boxed(|| self.leave_entries(host, &former))).await?.map(|()| Outputs::default())
    }

    async fn leave_entries(&self, host: &Host<'run>, former: &BTreeSet<&Hostname>) -> Result<(), DeploymentError> {
        let entrances = Entrances::new(&self.claimed);
        Box::pin(entrances.settle_moves(former)).await?;
        Box::pin(self.enter(host, None)).await?;
        let is_published = |owner: &Address| match self.readiness(owner) {
            Readiness::Ready => self.routes.contains_key(owner),
            Readiness::Awaiting | Readiness::Refused => self.routes.contains_key(owner) && self.state.work(&owner.child(Segment::Release)).is_some(),
            Readiness::AwaitingRestore(_) | Readiness::Excluded => false,
        };
        let workloads = self.claimed.state().published().map(|(workload, _)| workload).filter(|workload| is_published(&workload.owner())).collect::<BTreeSet<_>>();
        let publishing = entrances.holding(&workloads, async |entrances| {
            self.lead(entrances, &workloads, |state, workload| Ok(state.publication(workload).map_or_default(|publication| publication.split.clone()))).await?;
            entrances.settle(&workloads).await
        });
        Box::pin(publishing).await
    }

    // --- [ROUTES]

    async fn lead(
        &self,
        entrances: &Entrances<'_>,
        workloads: &BTreeSet<Address>,
        next: impl Fn(&Snapshot, &Address) -> Result<BTreeMap<Revision, routes::Version>, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let leading = entrances.holding(workloads, async |entrances| {
            let state = entrances.state();
            let splits = workloads.iter().map(|workload| Ok((workload.clone(), next(&state, workload)?))).collect::<Result<_, DeploymentError>>()?;
            entrances.publish_recorded(&splits, &self.connectivity(&state)).await
        });
        Box::pin(leading).await
    }

    // --- [CONTAINERS]

    pub(super) async fn publish_container(&self, owner: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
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
            Ok(is_routed.then(|| (revision, version())).into_iter().collect())
        };
        let (entrances, workloads) = (Entrances::new(&self.claimed), BTreeSet::from([owner.clone()]));
        self.lead(&entrances, &workloads, version).await?;
        Box::pin(self.claimed.hand_over(self, &before, owner)).await;
        entrances.settle(&workloads).await
    }

    pub(super) async fn withdraw_container(&self, owner: &Address, docker: &ProjectClient, leaving: &[Container]) -> Result<(), DeploymentError> {
        if self.state.publication(owner).is_none() {
            return Ok(());
        }
        let vacant = |state: &Snapshot, _: &Address| {
            let split = state.publication(owner).into_iter().flat_map(|publication| &publication.split);
            Ok(split.map(|(revision, version)| (*revision, routes::Version { backends: BTreeMap::new(), ..version.clone() })).collect())
        };
        self.lead(&Entrances::new(&self.claimed), &BTreeSet::from([owner.clone()]), vacant).await?;
        join_all(leaving.iter().map(|container| docker.drain_as_recorded(container, Duration::MAX))).await;
        Ok(())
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
            self.lead(entrances, &returning, |_, _| Ok(split.into_iter().flatten().map(|(revision, version)| (*revision, returned(version))).collect())).await
        });
        Box::pin(restoring).await
    }

    // --- [COMMITS]

    pub(super) async fn release_app(&self, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let app = Id::<{ Kind::App }>::from(name.clone());
        let takeover = Takeover { claimed: self.claimed, platform: self, app: &app };
        if step.request.withdrawal() == Some(&Withdrawal::Superseded) {
            return Box::pin(takeover.resume(step)).await;
        }
        let release = self.app(name)?;
        step.admit().await?;
        let registering = self.runs(release).filter(|run| run.trigger.is_deferred()).map(async |run| {
            let (address, registered) = (Address::from(&run.process), self.register(release, run).await);
            registered.map(|registration| (address.clone(), registration)).map_err(|error| error.at(address))
        });
        step.keep_secrets(Contents::into_secrets(DeploymentError::settled(registering).await?)).await?;
        self.reserve(release).await?;
        let (first, resumed) = (self.stage(release), step.request.receipt.is_some());
        let stage = match step.request.receipt_of::<Contents>().cloned() {
            Some(open) => {
                let renewed = open.renewed(first);
                step.submit(renewed.clone()).await?;
                renewed
            }
            None => first,
        };
        let starting = stage.parts.iter().filter(|(part, request)| part.kind() == Kind::Process && request.action != Action::Remove);
        starting.for_each(|(part, request)| self.claimed.run.progressed(Progress::Change { address: part.clone(), phase: Phase::Started { request: request.id, resumed } }));
        (stage.strategy.is_gradual() && !release.is_awaited).then(|| step.patience = Some(Duration::ZERO));
        let released = Box::pin(takeover.proceed(stage, step)).await;
        let machines = release.places.iter().filter_map(|on| Some((on.try_as_machine_ref()?.name(), self.host(on.try_as_machine_ref()?.name()).ok()?.runtime.get()?)));
        let stamped = join_all(machines.map(async |(on, runtime)| stamp(self.claimed.claim, &runtime.docker, Some(on)).await)).await;
        let (outputs, ()) = both(released, DeploymentError::collected(stamped))?;
        let (before, owner) = (self.claimed.state(), &release.owner);
        let left = before.published().map(|(workload, _)| workload).filter(|workload| release.declared.is_none() && owner.contains(workload)).collect::<BTreeSet<_>>();
        if !left.is_empty() {
            self.lead(&Entrances::new(&self.claimed), &left, |_, _| Ok(BTreeMap::new())).await?;
            Box::pin(self.claimed.hand_over(self, &before, owner)).await;
        }
        Ok(outputs)
    }

    fn stage(&self, release: &AppRelease<'run>) -> RolloutStage {
        let (state, now) = (self.claimed.state(), Timestamp::now());
        let declared = release.declared.and_then(|(_, contents)| contents.strategy()).cloned().unwrap_or_default();
        let is_stepwise = !self.claimed.environment.preview && self.review.decides_versions() && self.release.restores.is_none();
        let strategy = if is_stepwise { declared } else { Strategy { surge: declared.surge, ..Strategy::default() } };
        let placed = self.runs(release).filter(|run| !run.trigger.is_task()).map(|run| {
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
        RolloutStage { rollout: None, strategy, running: release.running(), parts: release.parts.clone(), placed, former, .. }
    }

    async fn reserve(&self, release: &AppRelease<'run>) -> Result<(), DeploymentError> {
        let Some((_, contents)) = release.declared else { return Ok(()) };
        let (state, images) = (self.claimed.state(), release.running().images);
        let version = ReleaseVersion { release: self.release.revision.id, contents, images: &images };
        let stores = |on: &ComputeTarget| release.runnable.get().and_then(|images| images.get(on)).is_some_and(|image| image.config.volumes.iter().flatten().next().is_some());
        let runs = self.runs(release).filter(|run| !run.trigger.is_task()).flat_map(|run| run.on.occupied().into_iter().map(move |(on, copies)| (run, on, copies)));
        let reserving = runs.filter(|(_, on, _)| stores(on)).map(async |(run, on, copies)| {
            let runtime = Platform::runtime(self, &on, self.claimed.claim).await?;
            let present = state.replicas_of(run.address()).present().filter(|member| member.on == on).map(|member| member.copies.count()).sum::<usize>();
            let Supply { version, .. } = Platform::supply(self, &state, &*runtime, &on, &run.process, &version).await?;
            runtime.reserve(&version, present + copies).await
        });
        DeploymentError::settled(reserving).await
    }
}

fn refused_starts(execution: &Execution<Infrastructure, DeploymentError>) -> BTreeMap<Address, RefusedStart> {
    let is_not_ready = |error: &DockerError| matches!(error, DockerError::NotReady { reason, .. } if *reason != NotReady::Abandoned);
    let is_refusal = |error: &DeploymentError| error.causes().any(|cause| !cause.class().is_transient() || cause.find().is_some_and(is_not_ready));
    let refused = execution.failures().filter_map(|(address, error)| match address.segments() {
        [app @ Segment::App(_), Segment::Artifacts | Segment::Ingress | Segment::Process(_) | Segment::Release] if is_refusal(error) =>
            Some((Address::from(app.clone()), [(address.clone(), error.to_string())])),
        _ => None,
    });
    let at = Timestamp::now();
    grouped(refused).into_iter().map(|(app, reasons)| (app, RefusedStart { at, reasons })).collect()
}
