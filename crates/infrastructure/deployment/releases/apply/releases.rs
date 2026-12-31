use core::mem::take;
use core::pin::pin;
use core::time::Duration;
use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::stream;
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator};
use oci_spec::image::Digest;
use secrecy::SecretSlice;
use tokio::sync::OnceCell;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::cluster::Cluster;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::{Domain, Hostname, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::Container;
use zirbana_docker::projects::{Observation, plan, replacement::Handover};
use zirbana_docker::{DockerError, NotReady, ProjectClient};
use zirbana_placement::resources::Run;
use zirbana_provisioning::execution::{Execution, Step, Unfinished};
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
use crate::application::builders::Engines;
use crate::application::container::launching;
use crate::application::image::{Engine, Runnable};
use crate::application::task::{Task, data_identity, data_shares};
use crate::application::{Attempts, Platform, Runtime, Supply, Version};
use crate::errors::{both, refused};
use crate::host::boxed;
use crate::host::progress::{Phase, Progress};
use crate::machines::servers;
use crate::machines::storage::reserved;
use crate::network::connectivity::hosts::Reported;
use crate::network::ingress::{self, Entrances, Gateway, dns};
use crate::plan::graph::{Planning, Readiness};
use crate::releases::rollouts::Takeover;
use crate::state::availability::Vacancy;
use crate::state::release::{BuildInputs, Contents, RefusedStart, ReleaseVersion, RolloutStage, Running, WaitingVersion};
use crate::state::replicas::{Placed, Replicas};
use crate::state::volumes::stamp;
use crate::state::work::routes::{self, WithdrawalCause};
use crate::state::work::steps::StepKind;
use crate::state::work::storage::ReservedAddress;
use crate::state::work::workloads::{self, Attempt, Containers, Purpose, TaskRun};
use crate::state::work::{Infrastructure, Receipt, Work};
use crate::state::{Snapshot, covers};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct AppRelease<'run> {
    pub declared: Option<(&'run App, &'run Contents)>,
    pub address: Address,
    places: BTreeSet<ComputeTarget>,
    parts: BTreeMap<Address, Request<Infrastructure>>,
    is_awaited: bool,
    name: Name,
    standing: Running,
    runnable: OnceCell<BTreeMap<ComputeTarget, Runnable>>,
}

impl<'run> AppRelease<'run> {
    pub(super) fn new(name: Name, declared: Option<(&'run App, &'run Contents)>, planning: &Planning<'_>, state: &Snapshot, (graph, release): (&Graph<Infrastructure>, Option<Uuid>)) -> Self {
        let owner = Address::from(Segment::App(name.clone()));
        let places = planning.placement.on(&owner).0.into_keys().filter(|on| planning.prepares(&on.into())).collect();
        let address = owner.child(Segment::Release);
        let own = graph.iter().filter(|change| change.part_of.as_ref() == Some(&address)).map(|change| (&change.address, change)).collect::<BTreeMap<_, _>>();
        let others = graph.changes().filter(|change| change.address.root() != address.root());
        let is_awaited = others.flat_map(Change::needs).any(|need| *need == address || own.contains_key(need));
        let parts = own.into_values().filter(|change| change.action.is_change());
        let parts = parts.map(|change| (change.address.clone(), Request::planned(change, BTreeMap::new(), release))).collect();
        let standing = state.outputs::<Contents>(&address).cloned().unwrap_or_default();
        Self { declared, address, places, parts, is_awaited, name, standing, runnable: OnceCell::new() }
    }

    fn app(&self) -> Result<&'run App, DeploymentError> { self.declared.map(|(app, _)| app).ok_or_else(|| refused(&self.address, "belongs to an app that is no longer declared")) }

    fn owner(&self) -> Address { Segment::App(self.name.clone()).into() }

    // --- [IMAGES]

    fn images(&self) -> BTreeMap<ComputeTarget, Digest> { self.runnable.get().into_iter().flatten().map(|(on, image)| (on.clone(), image.reference.digest.clone())).collect() }

    fn inputs(&self) -> Option<BuildInputs> { self.runnable.get()?.values().find_map(|image| image.inputs.clone()) }

    pub(super) fn image(&self, on: &Name) -> Option<&Digest> {
        let mut images = self.runnable.get()?.iter();
        images.find(|(target, _)| target.try_as_machine_ref().is_some_and(|machine| machine.name() == on)).map(|(_, image)| &image.reference.digest)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    fn app(&self, name: &Name) -> Result<&AppRelease<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| refused(&Segment::App(name.clone()).into(), "has no part in this release")) }

    fn runs(&self, release: &AppRelease<'run>) -> impl Iterator<Item = &'run Run> { self.deployment.assignment.placement.processes.iter().filter(|run| *run.process.app.name() == release.name) }

    // --- [ARTIFACTS]

    fn engines(&self) -> Engines<'_> {
        let engine = |machine: &Name| self.hosts.get(machine)?.runtime.get().map(|runtime| (&runtime.docker.docker, &runtime.daemon.platform));
        Engines::new(&self.claimed.environment.machines, engine, |machine| self.inventory.platform(machine))
    }

    pub(super) async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let release = self.app(name)?;
        let app = release.app()?;
        let engines = release.places.iter().filter_map(ComputeTarget::try_as_machine_ref).map(|on| {
            let host = self.host(on.name())?;
            let runtime = host.ready()?;
            Ok(Engine { machine: &host.machine.id, docker: &runtime.docker, platform: &runtime.daemon.platform })
        });
        let engines = engines.collect::<Result<Vec<_>, DeploymentError>>()?;
        let declared = match &app.source {
            Source::Image(source) => {
                let reference = &source.reference.reference;
                let standing = self.review.machine().and_then(|_| release.standing.images.values().next()).map(|digest| PinnedImage::new(reference, digest.clone()));
                let recorded = standing.or_else(|| self.released_image(&release.owner(), reference));
                Some(recorded.or_else(|| self.deployment.artifacts.images.get(reference).cloned()).ok_or_else(|| DockerError::Missing { subject: source.reference.to_string() })?)
            }
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => None,
        };
        let acquired = Box::pin(self.deployment.artifacts.builds.acquire(app, declared.as_ref(), engines, &self.engines())).await;
        let (runnable, failed): (BTreeMap<_, _>, Vec<_>) = acquired.into_iter().partition_result();
        DeploymentError::all(failed)?;
        let published = Box::pin(self.cluster_images(release, (app, declared.as_ref()))).await?;
        drop(release.runnable.set(runnable.into_iter().chain(published).collect()));
        OptionFuture::from(self.review.machine().map(|_| self.record_images(release))).await.unwrap_or(Ok(()))
    }

    async fn cluster_images(&self, release: &AppRelease<'run>, (app, declared): (&'run App, Option<&PinnedImage>)) -> Result<Vec<(ComputeTarget, Runnable)>, DeploymentError> {
        let (builds, former) = (&self.deployment.artifacts.builds, self.intended.releases.get(&release.name));
        let publishing = release.places.iter().filter_map(ComputeTarget::try_as_cluster_ref).map(async |cluster| {
            let on = ComputeTarget::from(cluster.clone());
            let (image, inputs) = match (declared, former) {
                (Some(image), _) => (image.clone(), None),
                (None, Some(former)) => {
                    let version = ReleaseVersion { release: self.release.revision.id, contents: &former.contents, images: &former.running.images, inputs: None };
                    let published = version.published(&on).ok_or_else(|| refused(&release.address, format!("keeps no image in a registry that {cluster} could take it from")))?;
                    (published, former.running.inputs.clone())
                }
                (None, None) => Box::pin(self.built(release, app, cluster)).await?,
            };
            Ok::<_, DeploymentError>((on, Runnable { inputs, ..Runnable::published(&builds.registry, &image.reference).await? }))
        });
        let published = DeploymentError::collected(join_all(publishing).await)?;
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
        let ready = self.hosts.values().find_map(|host| Some((&host.machine.id, host.runtime.get()?)));
        let (machine, runtime) = ready.ok_or_else(|| refused(&release.address, "is built from source, which takes a machine of this environment that answers"))?;
        let platforms = self.claimed.platforms(cluster, &self.claimed.state()).await?;
        let platforms = NEVec::try_from_vec(platforms).unwrap_or_else(|| NEVec::new(runtime.daemon.platform.clone()));
        let engines = platforms.nonempty_iter().map(|platform| Engine { machine, docker: &runtime.docker, platform }).collect::<NEVec<_>>();
        Box::pin(builds.image(app, &engines, &self.engines())).await
    }

    async fn record_images(&self, release: &AppRelease<'run>) -> Result<(), DeploymentError> {
        let (images, identity) = (release.images(), release.declared.map(|(_, contents)| contents.identity));
        let is_recorded = images.iter().all(|(on, digest)| release.standing.images.get(on) == Some(digest));
        let recording = identity.filter(|_| !is_recorded).map(|identity| self.claimed.record_images(&release.address, identity, &images));
        OptionFuture::from(recording).await.unwrap_or(Ok(()))
    }

    pub(super) fn waiting_releases(&self) -> BTreeMap<Address, WaitingVersion> {
        let waiting = self.apps.values().filter(|release| self.review.decides_versions() && self.missing.contains_key(&release.owner()) && release.runnable.get().is_some());
        let waiting = waiting.filter_map(|release| {
            let (owner, (_, contents)) = (release.owner(), release.declared?);
            let stage = RolloutStage { parts: BTreeMap::new(), placed: BTreeMap::new(), former: BTreeMap::new(), ..self.stage(release) };
            let (work, receipt) = (Work::from(contents.clone()), Receipt::from(stage));
            let known = self.state.waiting.get(&owner).map(|former| &former.request).filter(|former| former.work == work && former.receipt.as_ref() == Some(&receipt));
            let request = known.cloned().unwrap_or_else(|| {
                let basis = self.state.record(&release.address).and_then(Record::basis);
                Request { release: Some(self.release.revision.id), basis, receipt: Some(receipt), ..Request::new(Action::Update, work) }
            });
            let placed = self.runs(release).map(|run| (run.address(), run.on.occupied()));
            Some((owner.clone(), WaitingVersion { request, placed: placed.collect(), imports: self.grants.imported(&owner), refused: None }))
        });
        waiting.collect()
    }

    pub(super) fn settle_waiting(&self, state: &mut Snapshot, execution: &Execution<Infrastructure, DeploymentError>, next: BTreeMap<Address, WaitingVersion>) {
        let (claim, decides, mut refused, waiting) = (self.claimed.claim, self.review.decides_versions(), refused_starts(execution), take(&mut state.waiting));
        let left = waiting.into_iter().filter_map(|(app, version)| {
            let identity = |contents: Option<&Contents>| contents.map(|contents| contents.identity);
            let (awaited, is_missing) = (identity(version.request.work_of::<Contents>()), self.missing.contains_key(&app));
            let attempted = app.root().try_as_app_ref().filter(|_| !is_missing).and_then(|name| identity(self.apps.get(name)?.declared.map(|(_, contents)| contents)));
            let is_released = identity(state.work_of::<Contents>(&app.child(Segment::Release))) == awaited;
            let is_replaced = attempted.is_some() && attempted != awaited;
            let is_open = is_missing || execution.unfinished.keys().any(|address| app.contains(address)) || self.refusals.of(&app).is_some();
            let is_over = is_released || decides && (is_replaced || !is_open);
            let former = version.refused.filter(|_| !decides || attempted.is_none());
            let refused = refused.remove(&app).filter(|_| attempted == awaited).or(former);
            (!(is_over && covers(&self.release.covered, &app) && claim.writes(&app))).then(|| (app, WaitingVersion { refused, ..version }))
        });
        let left = left.collect();
        state.waiting = left;
        state.waiting.extend(next.into_iter().filter(|(app, _)| claim.writes(app)));
    }

    // --- [PROCESSES]

    async fn version(&self, release: &AppRelease<'run>, runtime: &dyn Runtime, on: &ComputeTarget, process: &ProcessReference) -> Result<Version<'static>, DeploymentError> {
        let (_, contents) = release.declared.ok_or_else(|| DeploymentError::Unplanned { name: release.name.clone() })?;
        let (state, images) = (self.claimed.state(), release.images());
        let version = ReleaseVersion { release: self.release.revision.id, contents, images: &images, inputs: None };
        let Supply { version, paths, .. } = Platform::supply(self, &state, runtime, on, process, &version).await?;
        self.record_paths(&process.into(), &on.into(), &paths).await?;
        Ok(version)
    }

    async fn register(&self, release: &AppRelease<'run>, Run { process, on, .. }: &Run) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let on = on.machines().next().ok_or_else(|| refused(&process.into(), "has no machine to run on"))?.clone().into();
        let runtime = Platform::docker_runtime(self, &on, self.claimed.claim)?;
        runtime.deferred(&self.version(release, &runtime, &on, process).await?)
    }

    pub(super) async fn run_task(&self, reference: &ProcessReference, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let run = self.placement.run(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let release = self.app(reference.app.name())?;
        let on = run.on.running().map(|(on, _)| on).chain(run.on.0.keys()).next().ok_or_else(|| refused(address, "has no machine and no cluster to run on"))?;
        let (app, state) = (release.app()?, self.claimed.state());
        let runtime = Platform::runtime(self, on, self.claimed.claim).await?;
        let started = match step.request.receipt_of::<workloads::Process>() {
            Some(Attempt::Started(TaskRun { target, .. })) => target.clone(),
            Some(Attempt::Due(_) | Attempt::Retired(_)) | None => None,
        };
        let clusters = [Some(on), started.as_ref()].into_iter().flatten().filter_map(ComputeTarget::try_as_cluster_ref).collect::<BTreeSet<_>>();
        let opening = clusters.into_iter().map(async |cluster| Ok::<_, DeploymentError>((cluster.clone(), self.claimed.namespace(cluster).await?)));
        let namespaces = DeploymentError::collected(join_all(opening).await)?.into_iter().collect::<BTreeMap<_, _>>();
        let unreached = |place: &ComputeTarget| refused(address, format!("was started on {place}, which this run did not reach. Bring it back, or look at what the task did and settle its request"));
        let attempts = |run: &TaskRun| {
            let place = run.target.as_ref().unwrap_or(on);
            match place {
                ComputeTarget::Machine(machine) => self.host(machine.name()).and_then(Host::ready).map(|earlier| &earlier.docker.docker as &dyn Attempts).map_err(|_| unreached(place)),
                ComputeTarget::Cluster(cluster) => namespaces.get(cluster).map(|namespace| namespace as &dyn Attempts).ok_or_else(|| unreached(place)),
            }
        };
        let task = Task { runtime: &*runtime, app, trigger: &run.trigger, last: state.last_runs.get(address).cloned() };
        let prepare = self.version(release, &*runtime, on, reference);
        let purpose = async {
            let (_, contents) = release.declared.ok_or_else(|| DeploymentError::Unplanned { name: release.name.clone() })?;
            let shares = data_shares(&self.placement.dependencies, &self.placement.resources.instances, address);
            let state = self.claimed.claim.with_current_writers().await?;
            let data = data_identity(&state, shares, |instance| {
                let serving = state.writer_of(instance).map(|server| self.host(server.name())?.ready()).transpose()?;
                Ok(serving.map(|serving| &serving.docker))
            });
            Ok(Purpose::Release { contents: contents.identity, data: data.await? })
        };
        Box::pin(task.run(attempts, purpose, prepare, step)).await
    }

    // --- [TRAFFIC]

    pub(super) async fn open_gateway(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let runtime = host.ready()?;
        let is_new = self.state.entrance(&host.machine.id).is_none() && !self.claimed.environment.preview;
        let left = self.leaving().into_iter().filter(|_| is_new).filter_map(|earlier| self.host(&earlier).ok()?.runtime.get());
        let accounts = stream::iter(left).then(async |former| ingress::account(&former.docker).await).try_filter_map(async |account| Ok::<_, DeploymentError>(account));
        let account = pin!(accounts).try_next().await?.or_else(|| self.claimed.state().ordered_at(&host.machine.id));
        let entered = Box::pin(self.enter(host, &runtime.observed, &runtime.desired, account.as_ref())).await;
        let state = self.claimed.claim.current().await?;
        match entered {
            Err(error) if state.may_return(&host.machine.id) && state.serving().next().is_some() => {
                tracing::warn!(machine = %host.machine.id, error = %Report::new(error), "its entrance stays out of service, and the others go on");
                Ok(())
            }
            entered => entered,
        }
    }

    async fn enter(&self, host: &Host<'run>, observed: &Observation, desired: &plan::Desired, account: Option<&SecretSlice<u8>>) -> Result<(), DeploymentError> {
        let (id, state) = (&host.machine.id, self.claimed.state());
        let server = self.claimed.server(host.machine, (&*state).into()).await?;
        let public = Reported { facts: host.facts(), server: server.as_ref() }.public(host.machine).unwrap_or_default();
        let reserved = reserved(self.claimed.environment, id).map(|address| state.outputs::<ReservedAddress>(&address)?.details).collect();
        let exposure = self.connectivity(&state).hosts.host(&id.into()).and_then(|located| self.claimed.exposure(&self.placement.routes, located, id, public, reserved));
        let exposure = exposure.ok_or_else(|| servers::unsupported(host.machine, "did not report the addresses its routes would answer on"))?;
        let settings = self.claimed.proxy_settings(&self.placement.routes, exposure).await?;
        let docker = &host.ready()?.docker;
        let opening = async || {
            let gateway = Gateway::observe(docker, id, observed, desired).await?;
            Entrances::claimed(&self.claimed, [&id.into()], async |entrances| Box::pin(entrances.open(&gateway, settings, account)).await).await
        };
        let is_relieved = self.claimed.with_preview_ingress(opening).await?;
        let state = self.claimed.claim.current().await?;
        let completed = Box::pin(self.claimed.complete_routes(&self.connectivity(&state))).await;
        completed.unwrap_or_else(|error| tracing::warn!(machine = %id, error = %Report::new(error), "an entrance does not carry every route yet"));
        let leading = is_relieved.then(|| Box::pin(self.claimed.readmit_entrance(host.machine)));
        match OptionFuture::from(leading).await.transpose()? {
            None | Some(Vacancy::Ready) => (),
            Some(Vacancy::Waiting { reason }) => tracing::warn!(machine = %id, reason, "visitors are not led to its entrance everywhere yet"),
        }
        Ok(())
    }

    pub(super) async fn leave_gateway(&self, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, state) = (self.host(name)?, self.claimed.claim.current().await?);
        if self.leaving().contains(name) {
            outlast(step, dns::expiry(&state, |_| true)).await?;
            let (docker, id, machine) = (&host.ready()?.docker, &host.machine.id, Address::from(&host.machine.id));
            let leave = async || Entrances::claimed(&self.claimed, [&machine], async |entrances| boxed(|| entrances.leave(id, WithdrawalCause::Undeclared)).await).await;
            while let Vacancy::Waiting { reason } = step.bounded(Box::pin(leave())).await?? {
                step.pause(ingress::PROBE_INTERVAL, &reason).await?;
            }
            return self.claimed.with_preview_ingress(async || Entrances::new(&self.claimed).close(docker, id).await).await.map(|()| Outputs::default());
        }
        let former = dns::former(self.placement.routes.iter(), &state);
        outlast(step, dns::expiry(&state, |hostname| former.contains(hostname))).await?;
        step.bounded(Box::pin(self.leave_entries(host, &former))).await?.map(|()| Outputs::default())
    }

    async fn leave_entries(&self, host: &Host<'run>, former: &BTreeSet<&Hostname>) -> Result<(), DeploymentError> {
        let docker = &host.ready()?.docker;
        Box::pin(Entrances::new(&self.claimed).settle_moves(former)).await?;
        let observed = docker.observe().await?;
        Box::pin(self.enter(host, &observed, &launching(&observed, BTreeSet::new()), None)).await?;
        let is_published = |owner: &Address| match self.readiness(owner) {
            Readiness::Ready => true,
            Readiness::AwaitingImports(_) | Readiness::AwaitingVersion(_) | Readiness::Refused(_) => self.state.work(&owner.child(Segment::Release)).is_some(),
            Readiness::AwaitingRestore(_) | Readiness::Excluded => false,
        };
        let workloads = self.routes.keys().filter(|owner| is_published(owner)).flat_map(|owner| self.published(owner)).collect::<BTreeSet<_>>();
        let publishing = Entrances::claimed(&self.claimed, &workloads, async |entrances| {
            let state = entrances.state();
            let versions = workloads.iter().filter_map(|workload| Some((workload.clone(), state.publication(workload)?.split.clone())));
            self.publish(entrances, &versions.collect()).await?;
            entrances.settle(&workloads).await
        });
        Box::pin(publishing).await
    }

    pub(super) async fn connect_tunnel(&self, zone: &Domain, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let tunnel = &Address::from(StepKind::Tunnel(zone));
        Entrances::claimed(&self.claimed, [tunnel], async |entrances| entrances.connect(tunnel, step).await).await
    }

    pub(super) async fn withdraw_certificate(&self, subject: &Hostname) -> Result<(), DeploymentError> {
        let entrances = self.claimed.claim.current().await?.serving().map(|(machine, _)| Address::from(&machine)).collect::<BTreeSet<_>>();
        Entrances::claimed(&self.claimed, &entrances, async |entrances| entrances.withdraw_certificate(subject).await).await
    }

    // --- [ROUTES]

    fn published(&self, owner: &Address) -> BTreeSet<Address> {
        let routed = self.routes.get(owner).into_iter().flatten().filter_map(|routed| routed.route.target.declared().cloned());
        routed.chain(self.state.published().map(|(workload, _)| workload).filter(|workload| owner.contains(workload))).collect()
    }

    async fn route(&self, owner: &Address, copies: &BTreeMap<Address, BTreeMap<String, ComputeTarget>>) -> Result<(), DeploymentError> {
        let before = self.claimed.state();
        let (routed, left): (BTreeSet<_>, BTreeSet<_>) = self.published(owner).into_iter().partition(|workload| self.placement.is_routed(workload));
        if routed.is_empty() && left.is_empty() {
            return Ok(());
        }
        let routing = Entrances::claimed(&self.claimed, routed.iter().chain(&left), async |entrances| {
            let state = entrances.state();
            let versions = routed.iter().map(|workload| {
                let backends = copies.get(workload).cloned().ok_or_else(|| refused(workload, "has no ready copy to answer for its routes"))?;
                let known = state.publication(workload).into_iter().flat_map(|publication| &publication.split).find(|(_, version)| version.backends == backends);
                let revision = known.map_or(self.release.revision, |(revision, _)| *revision);
                let routes = self.claimed.answerable(&state, self.placement.routes_to(workload));
                Ok((workload.clone(), BTreeMap::from([(revision, routes::Version { weight: NonZero::<u32>::MIN, backends, routes })])))
            });
            self.publish(entrances, &versions.collect::<Result<_, DeploymentError>>()?).await?;
            Ok(entrances.withdraw(&left).await?)
        });
        Box::pin(routing).await?;
        Box::pin(self.claimed.hand_over(self, &before, owner)).await;
        Ok(())
    }

    async fn publish(&self, entrances: &Entrances<'_>, versions: &BTreeMap<Address, BTreeMap<Revision, routes::Version>>) -> Result<(), DeploymentError> {
        let state = entrances.state();
        Box::pin(entrances.publish_recorded(versions, &self.connectivity(&state))).await
    }

    pub(super) async fn settle_routes(&self, workloads: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        if workloads.is_empty() { Ok(()) } else { Entrances::claimed(&self.claimed, workloads, async |entrances| entrances.settle(workloads).await).await }
    }

    // --- [CONTAINERS]

    pub(super) async fn publish_container(&self, owner: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        step.admit().await?;
        let locating = self.placement.container(owner).map(async |container| {
            let running = self.host(container.on.name())?.ready()?.docker.container(&self.claimed.project.container_name(container.id.name())).await?;
            Ok::<_, DeploymentError>(running.map(|running| (owner.clone(), BTreeMap::from([(running.id, container.on.clone().into())]))))
        });
        let copies = OptionFuture::from(locating).await.transpose()?.flatten().into_iter().collect();
        step.bounded(self.route(owner, &copies)).await??;
        if self.review.machine().is_some() {
            self.settle_routes(&self.published(owner)).await?;
        }
        Ok(Outputs::default())
    }

    pub(super) async fn withdraw_container(&self, owner: &Address, docker: &ProjectClient, leaving: &[Container]) -> Result<(), DeploymentError> {
        if self.state.publication(owner).is_none() {
            return Ok(());
        }
        let vacating = Entrances::claimed(&self.claimed, [owner], async |entrances| {
            let vacant = entrances.state().publication(owner).map(|publication| (owner.clone(), publication.without_backends(|_| true)));
            self.publish(entrances, &vacant.into_iter().collect()).await
        });
        vacating.await?;
        join_all(leaving.iter().map(|container| docker.drain_as_recorded(container))).await;
        Ok(())
    }

    pub(super) async fn restore_container(&self, owner: &Address) -> Result<(), DeploymentError> {
        let target = self.placement.container(owner).and_then(|container| Some((container, self.host(container.on.name()).ok()?.runtime.get()?)));
        let Some((container, docker)) = target.map(|(container, runtime)| (container, &runtime.recovery)) else { return Ok(()) };
        let roll_back = async || {
            let installed = docker.container(&self.claimed.project.container_name(container.id.name())).await?.map(|installed| installed.id);
            Ok(OptionFuture::from(installed.map(async |id| docker.settle(&id, Handover::RollBack).await)).await.unwrap_or(Ok(()))?)
        };
        let workloads = self.published(owner);
        if workloads.is_empty() {
            return roll_back().await;
        }

        let recorded = self.state.outputs::<workloads::Container>(owner).into_iter().flat_map(|Containers(places)| places.values()).flat_map(BTreeMap::values).map(String::as_str);
        let recorded = recorded.collect::<BTreeSet<_>>();
        let earlier = self.renewed(docker, &recorded).await?;
        let former = recorded.iter().copied().chain(earlier.values().map(String::as_str)).collect::<BTreeSet<_>>();
        let splits = workloads.iter().filter_map(|workload| {
            let publication = self.state.publication(workload)?;
            let is_former = |split: &&BTreeMap<_, routes::Version>| split.values().flat_map(|version| version.backends.keys()).all(|identity| former.contains(identity.as_str()));
            Some((workload.clone(), iter::once(&publication.split).chain(&publication.former).find(is_former)?.clone()))
        });
        let splits = splits.collect::<BTreeMap<_, _>>();
        let restoring = Entrances::claimed(&self.claimed, &workloads, async |entrances| {
            let state = entrances.state();
            let is_moved = |workload: &&Address| state.publication(workload).is_some_and(|publication| publication.is_switching() || splits.get(*workload) != Some(&publication.split));
            let moved = workloads.iter().filter(is_moved).cloned().collect();
            Box::pin(entrances.restore(&moved)).await?;
            roll_back().await?;
            let renewed = self.renewed(docker, &former).await?;
            let current = |(identity, place): (&String, &ComputeTarget)| (renewed.get(identity).unwrap_or(identity).clone(), place.clone());
            let returned = splits.iter().map(|(workload, split)| {
                let versions = split.iter().map(|(revision, version)| (*revision, routes::Version { backends: version.backends.iter().map(current).collect(), ..version.clone() }));
                (workload.clone(), versions.collect::<BTreeMap<_, _>>())
            });
            self.publish(entrances, &returned.collect()).await
        });
        Box::pin(restoring).await
    }

    async fn renewed(&self, docker: &ProjectClient, containers: &BTreeSet<&str>) -> Result<BTreeMap<String, String>, DeploymentError> {
        let asking = containers.iter().map(async |&id| Ok(docker.current(id).await?.map(|current| (id.to_owned(), current.id))));
        join_all(asking).await.into_iter().filter_map(Result::transpose).collect()
    }

    // --- [COMMITS]

    pub(super) async fn release_app(&self, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let app = Id::<{ Kind::App }>::try_from(name.clone())?;
        let takeover = Takeover { claimed: self.claimed, platform: self, app: &app };
        if step.request.withdrawal == Some(Withdrawal::Superseded) {
            return Box::pin(takeover.resume(step)).await;
        }
        let release = self.app(name)?;
        step.admit().await?;
        let registering = self.runs(release).filter(|run| run.trigger.is_deferred()).map(async |run| {
            let registered = self.register(release, run).await.map_err(|error| error.at(Address::from(&run.process)))?;
            Ok::<_, DeploymentError>(registered.secrets.registration().map(|registration| (Address::from(&run.process), registration.clone())))
        });
        let registrations = DeploymentError::collected(join_all(registering).await)?.into_iter().flatten().collect();
        step.keep_secrets(Contents::into_secrets(registrations)).await?;
        self.reserve(release).await?;
        let (first, resumed) = (self.stage(release), step.receipt().is_some());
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
        let (outputs, ()) = both(released, DeploymentError::all(stamped.into_iter().filter_map(Result::err)))?;
        if release.declared.is_none() {
            self.route(&release.owner(), &BTreeMap::new()).await?;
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
            let copies = self.placement.unmet.get(&process).map_or_else(|| run.on.copies(), |unmet| unmet.desired);
            let recorded = state.replicas.get(&process).map(|replicas| replicas.desired).filter(|desired| desired.copies == copies);
            let desired = recorded.unwrap_or(Desired { copies, since: now, cause: Cause::Declared });
            (process, Placed { desired, places: run.on.occupied() })
        });
        let owner = release.owner();
        let left = state.replicas.keys().filter(|process| release.declared.is_none() && owner.contains(process));
        let left = left.map(|process| (process.clone(), Placed { desired: Desired { copies: 0, since: now, cause: Cause::Declared }, places: BTreeMap::new() }));
        let placed = placed.chain(left).collect::<BTreeMap<_, _>>();
        let is_standing = |on: &ComputeTarget| match on {
            ComputeTarget::Machine(id) => self.claimed.find::<Machine>(id).is_some_and(|machine| state.availability(machine).accepts_work()),
            ComputeTarget::Cluster(id) => self.claimed.find::<Cluster>(id).is_some(),
        };
        let former = placed.iter().filter_map(|(process, next)| {
            let Replicas { desired, places, .. } = state.replicas.get(process).filter(|replicas| !replicas.places.is_empty() && !next.places.is_empty())?;
            let is_clustered = places.keys().chain(next.places.keys()).any(|on| matches!(on, ComputeTarget::Cluster(_)));
            let is_moved = is_clustered && places.keys().all(|on| !next.places.contains_key(on) && is_standing(on));
            is_moved.then(|| (process.clone(), Placed { desired: *desired, places: places.clone() }))
        });
        let former = former.collect();
        RolloutStage { rollout: None, strategy, images: release.images(), inputs: release.inputs(), parts: release.parts.clone(), placed, former, .. }
    }

    async fn reserve(&self, release: &AppRelease<'run>) -> Result<(), DeploymentError> {
        let Some((_, contents)) = release.declared else { return Ok(()) };
        let (state, images) = (self.claimed.state(), release.images());
        let version = ReleaseVersion { release: self.release.revision.id, contents, images: &images, inputs: None };
        let stores = |on: &ComputeTarget| release.runnable.get().and_then(|images| images.get(on)).is_some_and(|image| image.config.volumes.iter().flatten().next().is_some());
        let runs = self.runs(release).filter(|run| !run.trigger.is_task()).flat_map(|run| run.on.occupied().into_iter().map(move |(on, copies)| (run, on, copies)));
        let reserving = runs.filter(|(_, on, _)| stores(on)).map(async |(run, on, copies)| {
            let runtime = Platform::runtime(self, &on, self.claimed.claim).await?;
            let present = state.replicas.get(&run.address()).into_iter().flat_map(Replicas::present).filter(|member| member.on == on).map(|member| member.copies.count()).sum::<usize>();
            let Supply { version, .. } = Platform::supply(self, &state, &*runtime, &on, &run.process, &version).await?;
            runtime.reserve(&version, present + copies).await
        });
        DeploymentError::all(join_all(reserving).await.into_iter().filter_map(Result::err))
    }
}

fn refused_starts(execution: &Execution<Infrastructure, DeploymentError>) -> BTreeMap<Address, RefusedStart> {
    let is_not_ready = |error: &DockerError| matches!(error, DockerError::NotReady { reason, .. } if *reason != NotReady::Abandoned);
    let is_refusal = |error: &DeploymentError| error.leaves(None).any(|(_, leaf)| !leaf.class().is_transient() || leaf.find::<DockerError>().is_some_and(is_not_ready));
    let refused = execution.unfinished.iter().filter_map(|(address, unfinished)| match (address.segments(), unfinished) {
        ([app @ Segment::App(_), Segment::Artifacts | Segment::Ingress | Segment::Process(_) | Segment::Release], Unfinished::Failed(error)) if is_refusal(error) =>
            Some((Address::from(app.clone()), [(address.clone(), Report::new(error).to_string())])),
        _ => None,
    });
    let at = Timestamp::now();
    grouped(refused).into_iter().map(|(app, reasons)| (app, RefusedStart { at, reasons })).collect()
}

async fn outlast(step: &mut Step<'_, Infrastructure, DeploymentError>, remaining: Option<Duration>) -> Result<(), DeploymentError> {
    Ok(OptionFuture::from(remaining.map(|left| step.idle(sleep(left)))).await.transpose().map(drop)?)
}
