use core::pin::pin;
use core::time::Duration;
use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::models::RestartPolicyNameEnum;
use futures::future::{OptionFuture, join_all};
use futures::stream;
use futures::{StreamExt, TryStreamExt};
use itertools::{Either, Itertools, iproduct};
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator};
use oci_spec::image::Digest;
use secrecy::SecretSlice;
use tokio::sync::OnceCell;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::app::source::Source;
use zirbana::errors::grouped;
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::Container;
use zirbana_docker::projects::{Observation, plan::Policy, replacement::Handover};
use zirbana_docker::{Docker, DockerError, NotReady};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_provisioning::execution::{Execution, Step, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Withdrawal;
use zirbana_provisioning::record::{Record, Request};
use zirbana_registry::{PinnedImage, platforms};
use zirbana_rollouts::autoscaling::{Cause, Desired};
use zirbana_rollouts::rollout::Strategy;
use zirbana_state::records::Revision;

use super::Deploying;
use super::hosts::{self, Host};
use crate::application::artifacts::Artifact;
use crate::application::builders::MachineEngine;
use crate::application::configuration::{self, Configuration, Connected};
use crate::application::container::DockerRuntime;
use crate::application::image::{Engine, Runnable};
use crate::application::launching;
use crate::application::pods;
use crate::application::runtime::{Attempts, Platform, Runtime, Supply, Version};
use crate::application::task::{Task, data_identity, data_shares};
use crate::errors::{both, refused};
use crate::host::progress::{Phase, Progress};
use crate::network::ingress::{self, Entrances, Gateway, Settings, dns};
use crate::plan::Review;
use crate::plan::graph::Readiness;
use crate::plan::platform;
use crate::releases::candidates;
use crate::releases::rollouts::{Attendance, Takeover, hand_over};
use crate::state::Snapshot;
use crate::state::availability::Vacancy;
use crate::state::release::{BuildInputs, Contents, RefusedStart, ReleaseVersion, RolloutStage, Running, WaitingVersion};
use crate::state::replicas::{Placed, Replicas};
use crate::state::volumes::stamp;
use crate::state::work::routes::{self, WithdrawalCause};
use crate::state::work::workloads::{self, Attempt, Commands, Containers, Purpose, TaskRun};
use crate::state::work::{Infrastructure, Receipt, Resource, Work};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("app `{app}` was not released, as {} did not finish", needs.iter().format(", "))]
struct Unreleased {
    app: Name,
    needs: BTreeSet<Address>,
}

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
    pub(super) fn new(
        name: Name,
        declared: Option<(&'run App, &'run Contents)>,
        placement: &Placement,
        prepares: impl Fn(&Id<{ Kind::Machine }>) -> bool,
        state: &Snapshot,
        (graph, release): (&Graph<Infrastructure>, Option<Uuid>),
    ) -> Self {
        let address = Address::from(Segment::App(name.clone())).child(Segment::Release);
        let runs = placement.processes.iter().filter(|run| *run.process.app.name() == name);
        let machines = runs.clone().flat_map(|run| run.on.hosts()).filter(|on| prepares(on)).map(|on| on.clone().into());
        let clusters = runs.filter_map(|run| if let Assignment::Cluster { cluster, .. } = &run.on { Some(cluster.clone().into()) } else { None });
        let places = machines.chain(clusters).collect();
        let own = graph.iter().filter(|change| change.part_of.as_ref() == Some(&address)).map(|change| &change.address).chain([&address]).collect::<BTreeSet<_>>();
        let others = graph.changes().filter(|change| change.address.root() != address.root());
        let is_awaited = others.flat_map(Change::needs).any(|need| own.contains(need));
        let parts = graph.iter().filter(|change| change.part_of.as_ref() == Some(&address) && change.action.is_change());
        let parts = parts.map(|change| (change.address.clone(), requested(change, release))).collect();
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

    pub(super) fn runnable(&self, on: &ComputeTarget) -> Result<&Runnable, DeploymentError> {
        self.runnable.get().and_then(|images| images.get(on)).ok_or_else(|| refused(&self.address, format!("has no image on {on}")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    fn app(&self, name: &Name) -> Result<&AppRelease<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| refused(&Segment::App(name.clone()).into(), "has no part in this release")) }

    fn runs(&self, release: &AppRelease<'run>) -> impl Iterator<Item = &'run Run> { self.deployment.assignment.placement.processes.iter().filter(|run| *run.process.app.name() == release.name) }

    fn parts(&self, release: &AppRelease<'run>) -> BTreeSet<Address> {
        let processes = self.runs(release).filter(|run| !run.trigger.is_task() || run.trigger.is_deferred()).map(|run| Address::from(&run.process));
        let owner = release.owner();
        processes.chain(self.routes.contains_key(&owner).then(|| owner.child(Segment::Ingress))).collect()
    }

    pub(super) fn docker_runtime<'host>(&'host self, on: &'host Id<{ Kind::Machine }>, runtime: &'host hosts::Runtime, docker: &Docker) -> DockerRuntime<'host> {
        DockerRuntime {
            docker: docker.clone(),
            daemon: &runtime.daemon,
            project: &self.operator.project,
            observed: &runtime.observed,
            policy: &runtime.policy,
            claim: self.claim,
            environment: Some(self.named),
            machine: Some(on),
            devices: Some(&runtime.devices),
            addresses: BTreeSet::new(),
            declared: BTreeSet::new(),
            restart: RestartPolicyNameEnum::UNLESS_STOPPED,
            bound: self.bound,
        }
    }

    // --- [ARTIFACTS]

    fn engine_of(&self, machine: &Name) -> MachineEngine {
        match self.hosts.get(machine).and_then(|host| host.runtime.get()) {
            Some(runtime) => MachineEngine::Answering(runtime.docker.clone()),
            None => MachineEngine::Awaited(platform(self.inventory, machine)),
        }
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
        let is_shared = declared.is_some() || self.deployment.artifacts.builds.repository.is_some();
        let artifact = self.deployment.artifacts.builds.artifacts.get(name);
        let is_built = matches!(artifact, Some(Artifact::Build { .. } | Artifact::Open { .. }));
        OptionFuture::from(is_built.then(|| self.deployment.artifacts.builds.builders.reach_registries(self.run, &self.operator.project))).await.unwrap_or(Ok(()))?;
        let groups = engines.into_iter().into_group_map_by(|engine| match artifact.and_then(|artifact| artifact.supply(engine.machine.name())) {
            Some(_) => Some(engine.machine.to_string()),
            None => (!is_shared).then(|| platforms::display(engine.platform).to_string()),
        });
        let acquired = join_all(groups.into_values().filter_map(NEVec::try_from_vec).map(async |group| {
            let (image, inputs) = match &declared {
                Some(image) => (image.clone(), None),
                None => Box::pin(self.deployment.artifacts.builds.image(app, &group, |machine: &Name| self.engine_of(machine))).await?,
            };
            let acquiring = stream::iter(&group).map(async |engine| {
                let on = engine.machine;
                let acquired = self.deployment.artifacts.builds.acquire(app, &image, *engine).await;
                let acquired = acquired.map_err(|error| DeploymentError::from(error).at(Address::from(on)))?;
                Ok::<_, DeploymentError>((ComputeTarget::from(on.clone()), Runnable { inputs: inputs.clone(), ..Runnable::new(image.clone(), acquired) }))
            });
            Ok::<_, DeploymentError>(acquiring.buffered(self.bound.get()).collect::<Vec<_>>().await)
        }));
        let acquired = Box::pin(acquired).await.into_iter().flat_map(|group| group.unwrap_or_else(|error| vec![Err(error)]));
        let (runnable, failed): (BTreeMap<_, _>, Vec<_>) = acquired.partition_result();
        DeploymentError::all(failed)?;
        let published = Box::pin(self.cluster_images(release, (app, declared.as_ref()))).await?;
        drop(release.runnable.set(runnable.into_iter().chain(published).collect()));
        OptionFuture::from(self.review.machine().map(|_| self.record_images(release))).await.unwrap_or(Ok(()))
    }

    async fn cluster_images(&self, release: &AppRelease<'run>, (app, declared): (&'run App, Option<&PinnedImage>)) -> Result<Vec<(ComputeTarget, Runnable)>, DeploymentError> {
        let (builds, planner) = (&self.deployment.artifacts.builds, &self.deployment.assignment.planner);
        let former = planner.restored.or_else(|| Some(&planner.intended?.releases)).and_then(|releases| releases.get(&release.name));
        let publishing = release.places.iter().filter_map(ComputeTarget::try_as_cluster_ref).map(async |cluster| {
            let on = ComputeTarget::from(cluster.clone());
            let published = match (declared, former) {
                (Some(image), _) => pods::published(&builds.registry, &image.reference).await?,
                (None, Some(former)) => {
                    let version = ReleaseVersion { release: self.release.revision.id, contents: &former.contents, images: &former.running.images, inputs: former.running.inputs.as_ref() };
                    let acquired =
                        pods::acquired(&builds.registry, &version, &on).await?.ok_or_else(|| refused(&release.address, format!("keeps no image in a registry that {cluster} could take it from")))?;
                    Runnable { inputs: former.running.inputs.clone(), ..acquired }
                }
                (None, None) => {
                    let (image, inputs) = Box::pin(self.built(release, app, cluster)).await?;
                    Runnable { inputs, ..pods::published(&builds.registry, &image.reference).await? }
                }
            };
            Ok::<_, DeploymentError>((on, published))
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
        builds.repository.ok_or_else(|| refused(&release.address, format!("is built from source, and {cluster} takes its image from a registry. State `registry` in the environment")))?;
        let ready = self.hosts.values().find_map(|host| Some((&host.machine.id, host.runtime.get()?)));
        let (machine, runtime) = ready.ok_or_else(|| refused(&release.address, "is built from source, which takes a machine of this environment that answers"))?;
        let platforms = self.connections.platforms(cluster, &self.claim.state()).await?;
        let platforms = NEVec::try_from_vec(platforms).unwrap_or_else(|| NEVec::new(runtime.daemon.platform.clone()));
        let engines = platforms.nonempty_iter().map(|platform| Engine { machine, docker: &runtime.docker, platform }).collect::<NEVec<_>>();
        Box::pin(builds.image(app, &engines, |machine: &Name| self.engine_of(machine))).await
    }

    async fn record_images(&self, release: &AppRelease<'run>) -> Result<(), DeploymentError> {
        let (images, identity) = (release.images(), release.declared.map(|(_, contents)| contents.identity));
        let is_recorded = images.iter().all(|(on, digest)| release.standing.images.get(on) == Some(digest));
        let recording = identity.filter(|_| !is_recorded).map(|identity| candidates::record(&self.operator, self.claim, &release.address, identity, &images));
        OptionFuture::from(recording).await.unwrap_or(Ok(()))
    }

    pub(super) fn waiting_releases(&self) -> BTreeMap<Address, WaitingVersion> {
        let waiting = self.apps.values().filter(|release| self.missing.contains_key(&release.owner()) && release.runnable.get().is_some());
        let waiting = waiting.filter_map(|release| {
            let (owner, (_, contents)) = (release.owner(), release.declared?);
            let stage = RolloutStage { parts: BTreeMap::new(), placed: BTreeMap::new(), former: BTreeMap::new(), ..self.stage(release) };
            let (work, receipt) = (Work::from(contents.clone()), Receipt::from(stage));
            let known = self.state.waiting.get(&owner).map(|former| &former.request).filter(|former| former.work == work && former.receipt.as_ref() == Some(&receipt));
            let request = known.cloned().unwrap_or_else(|| Request {
                id: Uuid::new_v4(),
                at: Timestamp::now(),
                release: Some(self.release.revision.id),
                action: Action::Update,
                work,
                basis: self.state.record(&release.address).and_then(Record::basis),
                receipt: Some(receipt),
                ..
            });
            let placed = self.runs(release).map(|run| (Address::from(&run.process), run.on.targets().map(|(on, copies)| (on, copies.get())).collect()));
            Some((owner.clone(), WaitingVersion { request, placed: placed.collect(), imports: self.grants.imported(&owner), refused: None }))
        });
        waiting.collect()
    }

    // --- [PROCESSES]

    fn process(&self, app: &App, name: &Name) -> Result<Process, DeploymentError> {
        let process = app.process(name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        Ok(self.named.sized(&ProcessReference { app: app.id.clone(), process: name.clone() }, process))
    }

    async fn configured(&self, app: &App, on: &ComputeTarget, (name, process): (&Name, &Process)) -> Result<Configuration, DeploymentError> {
        let values = self.values();
        let program = values.process(app, (name, process));
        let used = app.resources.keys().map(|key| (app, key)).chain(program.connections());
        let read = |connected: &Connected<'_>| configuration::released(values, app, (name, process), self.release.revision.id, connected);
        match on {
            ComputeTarget::Machine(machine) => self.supplied(self.host(machine.name())?, program.owner(), used, None, read).await,
            ComputeTarget::Cluster(cluster) => self.supplied_pods(cluster, program.owner(), used, read).await,
        }
    }

    async fn register(&self, release: &AppRelease<'run>, Run { process: reference, on, .. }: &Run) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let on = on.hosts().next().ok_or_else(|| refused(&reference.into(), "has no machine to run on"))?;
        let (app, name) = (release.app()?, &reference.process);
        let host = self.host(on.name())?;
        let (runtime, image, process) = (host.ready()?, release.runnable(&on.clone().into())?, self.process(app, name)?);
        let configuration = self.configured(app, &on.clone().into(), (name, &process)).await?;
        self.docker_runtime(on, runtime, &runtime.docker).deferred(&Version { app, name, process: &process, image, configuration: &configuration, published: None, routes: &[] })
    }

    pub(super) async fn run_task(&self, reference: &ProcessReference, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let run = self.placement.processes.iter().find(|run| run.process == *reference).ok_or_else(|| refused(address, "is no longer declared"))?;
        let (release, name) = (self.app(reference.app.name())?, &reference.process);
        let machine = || run.on.hosts().next().map(|on| on.clone().into());
        let on = run.on.targets().next().map(|(on, _)| on).or_else(machine).ok_or_else(|| refused(address, "has no machine and no cluster to run on"))?;
        let (app, state) = (release.app()?, self.claim.state());
        let process = self.process(app, name)?;
        let runs_in = match &on {
            ComputeTarget::Machine(machine) => {
                let runtime = self.host(machine.name())?.ready()?;
                Runtime::Machine(self.docker_runtime(machine, runtime, &runtime.docker))
            }
            ComputeTarget::Cluster(_) => Platform::runtime(self, &on, self.claim).await?,
        };
        let started = match step.receipt().and_then(workloads::Process::receipt) {
            Some(Attempt::Started(TaskRun { target, .. })) => target.clone(),
            Some(Attempt::Due(_) | Attempt::Retired(_)) | None => None,
        };
        let clusters = [Some(&on), started.as_ref()].into_iter().flatten().filter_map(ComputeTarget::try_as_cluster_ref).collect::<BTreeSet<_>>();
        let opening = clusters.into_iter().map(async |cluster| Ok::<_, DeploymentError>((cluster.clone(), self.connections.namespace_on(cluster, &state, Some(self.claim)).await?)));
        let namespaces = DeploymentError::collected(join_all(opening).await)?.into_iter().collect::<BTreeMap<_, _>>();
        let unreached = |place: &ComputeTarget| refused(address, format!("was started on {place}, which this run did not reach. Bring it back, or look at what the task did and settle its request"));
        let attempts = |run: &TaskRun| {
            let place = run.target.as_ref().unwrap_or(&on);
            match place {
                ComputeTarget::Machine(machine) => self.host(machine.name()).and_then(Host::ready).map(|earlier| Attempts::Machine(&earlier.docker)).map_err(|_| unreached(place)),
                ComputeTarget::Cluster(cluster) => namespaces.get(cluster).map(Attempts::Cluster).ok_or_else(|| unreached(place)),
            }
        };
        let task = Task { runtime: runs_in, app, name, process: &process, last: state.last_runs.get(address).cloned() };
        let prepare = async { Ok((release.runnable(&on)?, self.configured(app, &on, (name, &process)).await?)) };
        let purpose = async {
            let (_, contents) = release.declared.ok_or_else(|| DeploymentError::Unplanned { name: release.name.clone() })?;
            let shares = data_shares(&self.placement.dependencies, &self.placement.resources.instances, address);
            let state = self.claim.with_current_writers().await?;
            let data = data_identity(&state, &self.operator.project, shares, |instance| {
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
        let is_new = self.state.entrance(&host.machine.id).is_none() && !self.named.preview;
        let left = self.leaving().into_iter().filter(|_| is_new).filter_map(|earlier| self.host(&earlier).ok()?.runtime.get());
        let accounts = stream::iter(left).then(async |former| ingress::account(&former.docker, &self.operator.project).await).try_filter_map(async |account| Ok::<_, DeploymentError>(account));
        let account = pin!(accounts).try_next().await?.or_else(|| self.claim.state().ordered_at(&host.machine.id));
        let entered = Box::pin(self.enter(host, (&runtime.observed, &runtime.policy), account.as_ref())).await;
        let state = self.claim.current().await?;
        match entered {
            Err(error) if state.may_return(&host.machine.id) && state.serving().next().is_some() => {
                tracing::warn!(machine = %host.machine.id, error = %Report::new(error), "its entrance stays out of service, and the others go on");
                Ok(())
            }
            entered => entered,
        }
    }

    async fn enter(&self, host: &Host<'run>, observed: (&Observation, &Policy), account: Option<&SecretSlice<u8>>) -> Result<(), DeploymentError> {
        let gateway = Gateway::new(&host.ready()?.docker, &self.operator.project, &host.machine.id);
        let settings = Settings::new(self.named, &self.placement.routes, self.exposure(host).await?, &self.operator.accounts)?;
        let opening = async || {
            let machine = Address::from(&host.machine.id);
            Entrances::claimed(&self.connections, self.claim, [&machine], async |entrances| Box::pin(entrances.open(&gateway, observed, settings, account)).await).await
        };
        let is_relieved = crate::releases::delivery::preview::gateway(&self.operator, self.run.interrupted(), opening).await?;
        let state = self.claim.current().await?;
        let completed = Box::pin(ingress::complete(self.run, &self.operator, None, &self.connectivity_with(&state, |_| None), |_| true)).await;
        completed.unwrap_or_else(|error| tracing::warn!(machine = %host.machine.id, error = %Report::new(error), "an entrance does not carry every route yet"));
        let leading = is_relieved.then(|| Box::pin(ingress::readmit(self.run, &self.operator, self.claim, host.machine)));
        match OptionFuture::from(leading).await.transpose()? {
            None | Some(Vacancy::Ready) => (),
            Some(Vacancy::Waiting { reason }) => tracing::warn!(machine = %host.machine.id, reason, "visitors are not led to its entrance everywhere yet"),
        }
        Ok(())
    }

    pub(super) async fn leave_gateway(&self, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, state) = (self.host(name)?, self.claim.current().await?);
        if self.leaving().contains(name) {
            outlast(step, dns::expiry(&state, |_| true)).await?;
            let (docker, id, machine) = (&host.ready()?.docker, &host.machine.id, Address::from(&host.machine.id));
            let leave = async || Entrances::claimed(&self.connections, self.claim, [&machine], async |entrances| entrances.leave(id, WithdrawalCause::Undeclared).await).await;
            while let Some(Vacancy::Waiting { reason }) = step.bounded(Box::pin(leave())).await??.map(Vacancy::from) {
                step.pause(ingress::PROBE_INTERVAL, &reason).await?;
            }
            let close = async || Entrances::new(&self.connections, self.claim).close(docker, id).await;
            return crate::releases::delivery::preview::gateway(&self.operator, self.run.interrupted(), close).await.map(|()| Outputs::default());
        }
        let former = dns::former(self.placement.routes.iter(), &state);
        outlast(step, dns::expiry(&state, |hostname| former.contains(hostname))).await?;
        step.bounded(Box::pin(self.leave_entries(host, &former))).await?.map(|()| Outputs::default())
    }

    async fn leave_entries(&self, host: &Host<'run>, former: &BTreeSet<&Hostname>) -> Result<(), DeploymentError> {
        let (docker, project) = (&host.ready()?.docker, &self.operator.project);
        Box::pin(Entrances::new(&self.connections, self.claim).settle_moves(former)).await?;
        let observed = docker.observe_project(project, self.bound).await?;
        Box::pin(self.enter(host, (&observed, &launching(&observed, BTreeSet::new())), None)).await?;
        let is_published = |owner: &Address| match self.readiness(owner) {
            Readiness::Ready => true,
            Readiness::AwaitingImports(_) | Readiness::AwaitingVersion(_) | Readiness::Refused(_) => self.state.work(&owner.child(Segment::Release)).is_some(),
            Readiness::AwaitingRestore(_) | Readiness::Excluded => false,
        };
        let workloads = self.routes.keys().filter(|owner| is_published(owner)).flat_map(|owner| self.published(owner)).collect::<BTreeSet<_>>();
        let publishing = Entrances::claimed(&self.connections, self.claim, &workloads, async |entrances| {
            let state = entrances.state();
            let versions = workloads.iter().filter_map(|workload| Some((workload.clone(), state.publication(workload)?.split.clone())));
            self.publish(entrances, &versions.collect()).await?;
            entrances.settle(&workloads).await
        });
        Box::pin(publishing).await
    }

    pub(super) async fn connect_tunnel(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let tunnel = address.parent().unwrap_or_else(|| address.clone());
        Box::pin(Entrances::claimed(&self.connections, self.claim, [&tunnel], async |entrances| entrances.connect(&tunnel, step).await)).await
    }

    pub(super) async fn withdraw_certificate(&self, subject: &Hostname) -> Result<(), DeploymentError> {
        let entrances = self.claim.current().await?.serving().map(|(machine, _)| Address::from(&machine)).collect::<BTreeSet<_>>();
        Entrances::claimed(&self.connections, self.claim, &entrances, async |entrances| entrances.withdraw_certificate(subject).await).await
    }

    pub(super) async fn announce(&self, host: &Hostname, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        Box::pin(Entrances::new(&self.connections, self.claim).announce(host, step)).await
    }

    // --- [ROUTES]

    fn published(&self, owner: &Address) -> BTreeSet<Address> {
        let routed = self.routes.get(owner).into_iter().flatten().filter_map(|routed| routed.route.target.declared().cloned());
        routed.chain(self.state.published().map(|(workload, _)| workload).filter(|workload| owner.contains(workload))).collect()
    }

    async fn route(&self, owner: &Address, copies: &BTreeMap<Address, BTreeMap<String, ComputeTarget>>) -> Result<(), DeploymentError> {
        let before = self.claim.state();
        let (routed, left): (BTreeSet<_>, BTreeSet<_>) = self.published(owner).into_iter().partition(|workload| self.placement.is_routed(workload));
        if routed.is_empty() && left.is_empty() {
            return Ok(());
        }
        let routing = Entrances::claimed(&self.connections, self.claim, routed.iter().chain(&left), async |entrances| {
            let state = entrances.state();
            let versions = routed.iter().map(|workload| {
                let backends = copies.get(workload).cloned().ok_or_else(|| refused(workload, "has no ready copy to answer for its routes"))?;
                let known = state.publication(workload).into_iter().flat_map(|publication| &publication.split).find(|(_, version)| version.backends == backends);
                let revision = known.map_or(self.release.revision, |(revision, _)| *revision);
                let routes = ingress::answerable(self.named, &state, self.placement.routes_to(workload));
                Ok((workload.clone(), BTreeMap::from([(revision, routes::Version { weight: NonZero::<u32>::MIN, backends, routes })])))
            });
            self.publish(entrances, &versions.collect::<Result<_, DeploymentError>>()?).await?;
            Ok(entrances.withdraw(&left).await?)
        });
        Box::pin(routing).await?;
        Box::pin(hand_over(self.run, &self.operator, self, (self.claim, &before), owner)).await;
        Ok(())
    }

    async fn publish(&self, entrances: &Entrances<'_>, versions: &BTreeMap<Address, BTreeMap<Revision, routes::Version>>) -> Result<(), DeploymentError> {
        let state = entrances.state();
        Box::pin(entrances.publish_recorded(versions, &self.connectivity_with(&state, |_| None))).await
    }

    async fn renewed(&self, engines: &[&Docker], containers: &BTreeSet<&str>) -> Result<BTreeMap<String, String>, DeploymentError> {
        let asking = iproduct!(engines, containers).map(async |(docker, id)| Ok(docker.renewed(&self.operator.project, id).await?.map(|current| ((*id).to_owned(), current.id))));
        join_all(asking).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn return_routes(
        &self,
        workloads: &BTreeSet<Address>,
        (engines, containers): (&[&Docker], &BTreeSet<&str>),
        returning: impl AsyncFnOnce() -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        if workloads.is_empty() {
            return returning().await;
        }
        let earlier = self.renewed(engines, containers).await?;
        let containers = containers.iter().copied().chain(earlier.values().map(String::as_str)).collect::<BTreeSet<_>>();
        let standing = workloads.iter().filter_map(|workload| {
            let publication = self.state.publication(workload)?;
            let stands = |split: &&BTreeMap<_, routes::Version>| split.values().flat_map(|version| version.backends.keys()).all(|identity| containers.contains(identity.as_str()));
            Some((workload.clone(), iter::once(&publication.split).chain(&publication.former).find(stands)?.clone()))
        });
        let standing = standing.collect::<BTreeMap<_, _>>();
        let restoring = Entrances::claimed(&self.connections, self.claim, workloads, async |entrances| {
            let state = entrances.state();
            let is_moved = |workload: &&Address| state.publication(workload).is_some_and(|publication| publication.is_switching() || standing.get(*workload) != Some(&publication.split));
            let moved = workloads.iter().filter(is_moved).cloned().collect();
            Box::pin(entrances.restore(&moved)).await?;
            returning().await?;
            let renewed = self.renewed(engines, &containers).await?;
            let current = |(identity, place): (&String, &ComputeTarget)| (renewed.get(identity).unwrap_or(identity).clone(), place.clone());
            let returned = standing.iter().map(|(workload, split)| {
                let versions = split.iter().map(|(revision, version)| (*revision, routes::Version { backends: version.backends.iter().map(current).collect(), ..version.clone() }));
                (workload.clone(), versions.collect::<BTreeMap<_, _>>())
            });
            self.publish(entrances, &returned.collect()).await
        });
        Box::pin(restoring).await
    }

    pub(super) async fn settle_routes(&self, workloads: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        if workloads.is_empty() { Ok(()) } else { Entrances::claimed(&self.connections, self.claim, workloads, async |entrances| entrances.settle(workloads).await).await }
    }

    // --- [CONTAINERS]

    pub(super) async fn publish_container(&self, owner: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        step.admit().await?;
        let container = self.placement.resources.containers.iter().find(|container| Address::from(&container.id) == *owner);
        let locating = container.map(async |container| {
            let running = self.host(container.on.name())?.ready()?.docker.container(&self.operator.project.container_name(container.id.name())).await?;
            Ok::<_, DeploymentError>(running.map(|running| (owner.clone(), BTreeMap::from([(running.id, container.on.clone().into())]))))
        });
        let copies = OptionFuture::from(locating).await.transpose()?.flatten().into_iter().collect();
        step.bounded(self.route(owner, &copies)).await??;
        if self.review.machine().is_some() {
            self.settle_routes(&self.published(owner)).await?;
        }
        Ok(Outputs::default())
    }

    pub(super) async fn withdraw_container(&self, owner: &Address, docker: &Docker, leaving: &[Container]) -> Result<(), DeploymentError> {
        if self.state.publication(owner).is_none() {
            return Ok(());
        }
        let vacating = Entrances::claimed(&self.connections, self.claim, [owner], async |entrances| {
            let vacant = entrances.state().publication(owner).map(|publication| (owner.clone(), publication.without_backends(|_| true)));
            self.publish(entrances, &vacant.into_iter().collect()).await
        });
        vacating.await?;
        join_all(leaving.iter().map(|container| docker.drain_as_recorded(&self.operator.project, container))).await;
        Ok(())
    }

    pub(super) async fn restore_container(&self, owner: &Address) -> Result<(), DeploymentError> {
        let project = &self.operator.project;
        let placed = self.placement.resources.containers.iter().find(|container| Address::from(&container.id) == *owner);
        let target = placed.and_then(|container| Some((container, self.host(container.on.name()).ok()?.runtime.get()?)));
        let Some((container, host)) = target else { return Ok(()) };
        let former =
            self.state.outputs::<workloads::Container>(owner).into_iter().flat_map(|Containers(places)| places.values()).flat_map(BTreeMap::values).map(String::as_str).collect::<BTreeSet<_>>();
        let roll_back = async || {
            let installed = host.recovery.container(&project.container_name(container.id.name())).await?.map(|installed| installed.id);
            Ok(OptionFuture::from(installed.map(async |id| host.recovery.settle(project, &id, Handover::RollBack).await)).await.unwrap_or(Ok(()))?)
        };
        self.return_routes(&self.published(owner), (&[&host.recovery], &former), roll_back).await
    }

    // --- [COMMITS]

    pub(super) async fn release_app(&self, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let app = Id::<{ Kind::App }>::try_from(name.clone())?;
        let takeover = Takeover { run: self.run, operator: &self.operator, platform: self, claim: self.claim, app: &app };
        if step.request.withdrawal == Some(Withdrawal::Superseded) {
            return Box::pin(takeover.resume(step)).await;
        }
        let release = self.app(name)?;
        let refused = self.parts(release).into_iter().filter_map(|part| {
            let (class, reason) = self.deployment.refusals.of(&part)?;
            Some((part.clone(), DeploymentError::reported(class, reason)))
        });
        let refused = refused.collect::<Vec<_>>();
        if !refused.is_empty() {
            return Err(unreleased(step, release, refused));
        }
        step.admit().await?;
        let deferred = self.runs(release).filter(|run| run.trigger.is_deferred()).map(async |run| (Address::from(&run.process), self.register(release, run).await));
        let (registered, unregistered): (Vec<_>, Vec<_>) = join_all(deferred).await.into_iter().partition_map(|(process, registered)| match registered {
            Ok(outputs) => Either::Left((process, outputs)),
            Err(error) => Either::Right((process, error)),
        });
        if !unregistered.is_empty() {
            return Err(unreleased(step, release, unregistered));
        }
        let registrations = registered.into_iter().filter_map(|(process, outputs)| Some((process, outputs.secrets.registration()?.clone()))).collect();
        step.keep_secrets(Contents::into_secrets(Commands { registrations })).await?;
        self.reserve(release).await?;
        let (first, resumed) = (self.stage(release), step.receipt().is_some());
        let stage = match step.receipt().and_then(Contents::receipt).cloned() {
            Some(open) => {
                let renewed = open.renewed(first);
                step.submit(renewed.clone()).await?;
                renewed
            }
            None => first,
        };
        let starting = stage.parts.iter().filter(|(part, request)| part.kind() == Kind::Process && request.action != Action::Remove);
        starting.for_each(|(part, request)| self.run.progressed(Progress::Change { address: part.clone(), phase: Phase::Started { request: request.id, resumed } }));
        let attendance = match (stage.strategy.is_gradual(), release.is_awaited) {
            (false, _) => Attendance::Throughout,
            (true, true) => Attendance::UntilServing,
            (true, false) => Attendance::UntilWaiting,
        };
        let released = Box::pin(takeover.proceed(stage, step, attendance)).await;
        let machines = release.places.iter().filter_map(|on| Some((on.try_as_machine_ref()?.name(), self.host(on.try_as_machine_ref()?.name()).ok()?.runtime.get()?)));
        let stamped = join_all(machines.map(async |(on, runtime)| stamp(self.claim, &runtime.docker, Some(on)).await)).await;
        let (outputs, ()) = both(released, DeploymentError::all(stamped.into_iter().filter_map(Result::err)))?;
        if release.declared.is_none() {
            self.route(&release.owner(), &BTreeMap::new()).await?;
        }
        Ok(outputs)
    }

    fn stage(&self, release: &AppRelease<'run>) -> RolloutStage {
        let (state, now) = (self.claim.state(), Timestamp::now());
        let declared = release.declared.and_then(|(_, contents)| contents.strategy()).cloned().unwrap_or_default();
        let is_stepwise = !self.named.preview && self.review.restates() && !matches!(self.review, Review::Repair(_)) && self.release.restores.is_none();
        let strategy = if is_stepwise { declared } else { Strategy { surge: declared.surge, ..Strategy::default() } };
        let placed = self.runs(release).filter(|run| !run.trigger.is_task()).map(|run| {
            let process = Address::from(&run.process);
            let copies = self.placement.unmet.get(&process).map_or_else(|| run.on.copies(), |unmet| unmet.desired);
            let recorded = state.replicas.get(&process).map(|replicas| replicas.desired).filter(|desired| desired.copies == copies);
            let desired = recorded.unwrap_or(Desired { copies, since: now, cause: Cause::Declared });
            (process, Placed { desired, places: run.on.targets().map(|(on, copies)| (on, copies.get())).collect() })
        });
        let owner = release.owner();
        let left = state.replicas.keys().filter(|process| release.declared.is_none() && owner.contains(process));
        let left = left.map(|process| (process.clone(), Placed { desired: Desired { copies: 0, since: now, cause: Cause::Declared }, places: BTreeMap::new() }));
        let placed = placed.chain(left).collect::<BTreeMap<_, _>>();
        let is_standing = |on: &ComputeTarget| match on {
            ComputeTarget::Machine(id) => self.named.machines.iter().any(|machine| machine.id == *id && state.availability(machine).accepts_work()),
            ComputeTarget::Cluster(id) => self.named.clusters.iter().any(|cluster| cluster.id == *id),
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
        let (state, images) = (self.claim.state(), release.images());
        let version = ReleaseVersion { release: self.release.revision.id, contents, images: &images, inputs: None };
        let stores = |on: &ComputeTarget| release.runnable(on).is_ok_and(|image| image.config.volumes.iter().flatten().next().is_some());
        let runs = self.runs(release).filter(|run| !run.trigger.is_task()).flat_map(|run| run.on.targets().map(move |(on, copies)| (run, on, copies.get())));
        let reserving = runs.filter(|(_, on, _)| stores(on)).map(async |(run, on, copies)| {
            let runtime = Platform::runtime(self, &on, self.claim).await?;
            let present = state.replicas.get(&Address::from(&run.process)).into_iter().flat_map(Replicas::present).filter(|member| member.on == on).map(|member| member.copies.count()).sum::<usize>();
            Platform::supply(self, &state, (&run.process, &version, &on), async |Supply { version, .. }| runtime.reserve(&version, present + copies).await).await
        });
        DeploymentError::all(join_all(reserving).await.into_iter().filter_map(Result::err))
    }
}

fn requested(change: &Change<Infrastructure>, release: Option<Uuid>) -> Request<Infrastructure> {
    Request {
        id: Uuid::new_v4(),
        at: Timestamp::now(),
        release,
        action: change.action,
        work: change.work.clone(),
        dependencies: change.needs().into_iter().cloned().collect(),
        references: change.references.clone(),
        scope: change.scope.clone(),
        protected: change.protected,
        basis: change.basis,
        receipt: None,
        ..
    }
}

fn unreleased(step: &Step<'_, Infrastructure, DeploymentError>, release: &AppRelease<'_>, failures: Vec<(Address, DeploymentError)>) -> DeploymentError {
    let class = failures.iter().map(|(_, error)| error.class()).max().unwrap_or(FailureClass::Unavailable);
    let failures = grouped::<_, _, Vec<_>>(failures.into_iter().map(|(part, error)| (part, [error])));
    let parts = failures.into_iter().map(|(part, errors)| {
        step.settle_part(&part, DeploymentError::all(errors).map(|()| Outputs::default()));
        part
    });
    DeploymentError::foreign(class, Unreleased { app: release.name.clone(), needs: parts.collect() })
}

pub(super) fn refused_starts(execution: &Execution<Infrastructure, DeploymentError>) -> BTreeMap<Address, RefusedStart> {
    let is_not_ready = |error: &DockerError| matches!(error, DockerError::NotReady { reason, .. } if *reason != NotReady::Abandoned);
    let is_refusal =
        |error: &DeploymentError| error.leaves(None).any(|(_, leaf)| leaf.find::<Unreleased>().is_none() && (!leaf.class().is_transient() || leaf.find::<DockerError>().is_some_and(is_not_ready)));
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
