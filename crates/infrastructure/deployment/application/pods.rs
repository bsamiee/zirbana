use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::{HealthConfig, ImageConfig};
use futures::future::{OptionFuture, join, join3};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use oci_spec::image::Os;
use secrecy::ExposeSecret;
use serde::Deserialize;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::api;
use zirbana::app::process::{Lifecycle, Process};
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_docker::Project;
use zirbana_docker::containers::health::check;
use zirbana_docker::containers::supervision;
use zirbana_kubernetes::program::{Exposure, File, Listener, Login, Mount, Probe, Program, Protocol, User};
use zirbana_kubernetes::tasks::{self, Attempt, Dispatch, ExitCause};
use zirbana_kubernetes::versions::{self, PodStatus};
use zirbana_kubernetes::{KubernetesError, Namespace, ObjectName};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_registry::{Client, PinnedImage, ResolvedImage};
use zirbana_reverse_proxy::traefik;
use zirbana_service_manager::supervision::{Check, Stop};

use super::configuration::Configuration;
use super::image::Runnable;
use super::runtime::{Outcome, Output, Presence, Progress, Resumed, Version};
use crate::DeploymentError;
use crate::clusters::{claim_name, named_version, service_name, version};
use crate::containers::volumes::claims;
use crate::errors::refused;
use crate::host::ownership::Component;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::Backend;
use crate::observation::{origin, workload};
use crate::operator::Operator;
use crate::state::Claim;
use crate::state::release::ReleaseVersion;
use crate::state::replicas::{Copies, Member, Service, after};
use crate::state::volumes::{NamedVolume, VolumeSource, Volumes};
use crate::state::work::workloads::Exit;

// --- [VALUES] --------------------------------------------------------------------------

const PROGRESS_DEADLINE: Duration = Duration::from_mins(10);
const PATIENCE: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct PodRuntime<'run> {
    pub namespace: Namespace,
    pub cluster: Id<{ Kind::Cluster }>,
    pub registry: Arc<Client>,
    pub project: &'run Project,
    pub environment: &'run Environment,
    pub claim: &'run Claim,
    pub exposed: BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> PodRuntime<'run> {
    pub(crate) async fn open(
        operator: &'run Operator<'run>,
        environment: &'run Environment,
        on: &Id<{ Kind::Cluster }>,
        claim: &'run Claim,
        connectivity: &Connectivity<'_>,
    ) -> Result<Self, DeploymentError> {
        let namespace = operator.connections(environment).namespace_on(on, connectivity.state, Some(claim)).await?;
        let processes = connectivity.placement.processes.iter().map(|run| Address::from(&run.process)).chain(connectivity.state.replicas.keys().cloned());
        let exposed = processes.filter(|process| connectivity.places(process).iter().any(|place| place.try_as_cluster_ref() != Some(on))).collect();
        Ok(Self { namespace, cluster: on.clone(), registry: operator.registry()?, project: &operator.project, environment, claim, exposed })
    }

    pub(super) fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&(&self.cluster).into(), reason) }
}

// --- [PLANS]

pub(crate) fn unsupported((document, environment): (&Document, &Environment), placement: &Placement) -> Vec<DeploymentError> {
    let clustered = placement.processes.iter().filter_map(|run| if let Assignment::Cluster { cluster, .. } = &run.on { Some((run, cluster)) } else { None });
    let processes = clustered.flat_map(|(run, cluster)| {
        let app = document.app(run.process.app.name());
        let is_built = app.is_some_and(|app| !matches!(app.source, Source::Image(_)));
        let files = app.and_then(|app| Some((app, app.process(&run.process.process)?))).into_iter();
        let files = files.flat_map(|(app, process)| app.files.iter().filter(|(path, _)| !process.files.contains_key(*path)).chain(&process.files));
        let is_owned = |owner: &str| !owner.split(':').all(|name| matches!(name, "0" | "root"));
        let owned = files.filter_map(|(path, file)| Some((path, file.owner.as_ref()?))).find(|(_, owner)| is_owned((*owner).as_ref()));
        let reasons = [
            run.trigger.is_deferred().then(|| format!("runs on a schedule or by hand, and no command starts a process in {cluster} yet")),
            (is_built && document.registry(environment).is_none()).then(|| format!("is built from source, and {cluster} takes its image from a registry. State `registry` in the environment")),
            (is_built && environment.machines.is_empty()).then(|| format!("is built from source, which takes a machine of this environment, also where it runs in {cluster}")),
            owned.map(|(path, owner)| format!("gives `{path}` to `{owner}`, and files in {cluster} belong to root and the group of the program's user. Leave out `owner`")),
        ];
        reasons.into_iter().flatten().map(|reason| refused(&Address::from(&run.process), reason)).collect_vec()
    });
    let volumes = placement.resources.volumes.iter().filter(|volume| volume.on.iter().any(|on| matches!(on, ComputeTarget::Cluster(_))));
    processes.chain(volumes.filter_map(claims::unsupported)).collect()
}

// --- [IMAGES]

pub(crate) fn released(ReleaseVersion { contents, images, .. }: &ReleaseVersion<'_>, on: &ComputeTarget) -> Option<PinnedImage> {
    let digest = images.get(on).or_else(|| images.values().next())?;
    contents.registry_images([digest]).next().map(|reference| PinnedImage::new(&reference, digest.clone()))
}

pub(crate) async fn published(registry: &Client, reference: &Reference) -> Result<Runnable, DeploymentError> {
    #[derive(Deserialize)]
    struct Published {
        config: Option<ImageConfig>,
    }
    let ResolvedImage { image, variants, .. } = registry.resolve(reference).await?;
    let linux = variants.iter().find(|variant| *variant.platform.os() == Os::Linux).map_or(&image.digest, |variant| &variant.manifest);
    let Published { config } = registry.configuration(&image.with_digest(linux.clone())).await?;
    Ok(Runnable { reference: image, inputs: None, config: config.unwrap_or_default(), revision: None })
}

pub(crate) async fn acquired(registry: &Client, release: &ReleaseVersion<'_>, on: &ComputeTarget) -> Result<Option<Runnable>, DeploymentError> {
    let acquiring = released(release, on).map(async |image| published(registry, &image.reference).await);
    OptionFuture::from(acquiring).await.transpose()
}

// --- [PROGRAMS]

pub(crate) fn outline((app, process): (&App, &Process), run: &Run<()>, (image, config): (PinnedImage, &ImageConfig), exposure: Exposure, volumes: &Volumes) -> Result<Program, DeploymentError> {
    let listener = run.port.map(|port| Listener {
        port,
        protocol: match process.protocol() {
            api::Protocol::Http1 => Protocol::Http1,
            api::Protocol::Http2 => Protocol::Http2,
        },
        exposure,
        drain: run.keep.drains_within().into(),
    });
    let probes = (!run.trigger.is_task()).then_some(&run.keep);
    Ok(Program {
        image,
        command: run.command(&app.source)?,
        listener,
        readiness: probes.and_then(|keep| readiness(keep, config)),
        ready_within: probes.map(|keep| keep.starts_within().into()),
        liveness: probes.and_then(liveness),
        stop: Stop { signal: run.keep.stop.signal, within: run.keep.stop.within.into() },
        user: user(config),
        memory: run.memory.map(|memory| memory.0),
        millicpus: run.cpus.map(quantities::Cpus::thousandths),
        gpus: run.gpus,
        mounts: mounts(volumes, run),
        ..
    })
}

fn mounts(volumes: &Volumes, run: &Run<()>) -> BTreeMap<String, Mount> {
    let mounts = run.mounts.iter().map(|(path, volume)| {
        let source = volumes.named.get(volume).map_or_else(|| VolumeSource::whole(claim_name(volumes, volume)), NamedVolume::source);
        (path.to_string(), Mount { claim: source.volume, folder: source.subpath, read_only: source.read_only })
    });
    mounts.collect()
}

impl PodRuntime<'_> {
    async fn program(&self, version: &Version<'_>, release: Option<Uuid>) -> Result<Program, DeploymentError> {
        let Version { app, process, image, configuration, .. } = *version;
        let Configuration { variables, files, site, hosts, .. } = configuration;
        let reference = version.reference();
        let run = Run::of(app, reference.clone(), process);
        let revision = release.map(|release| release.to_string());
        let component = Component::Process { process: reference.clone(), replica: None };
        let service = workload(&origin(self.project, Some(self.environment)), Some(&component), None, revision.as_deref());
        let own = version.defaults().chain(version.identity(release)).map(|(variable, value)| (variable.to_owned(), value)).chain(version.instrumentation(&service));
        let own = own.map(|(variable, value)| (variable, value.into_bytes().into()));
        let content = site.iter().map(|bytes| (Version::SITE_FILE.to_owned(), File { contents: bytes.clone().into(), .. }));
        let files = files.iter().map(|file| (file.path.clone(), File { contents: file.content.expose_secret().to_vec().into(), mode: u16::try_from(file.mode).unwrap_or(0o600) }));
        let architectures = self.registry.resolve(&image.reference.reference).await?.architectures();
        let exposure = if self.exposed.contains(&Address::from(&reference)) { Exposure::Nodes } else { Exposure::Cluster };
        Ok(Program {
            login: self.registry.login(&image.reference).await?.as_ref().map(Login::from),
            architectures,
            variables: own.chain(variables.iter().map(|(variable, value)| (variable.clone(), value.into()))).collect(),
            files: content.chain(files).collect(),
            hosts: grouped(hosts.iter().map(|(hostname, address)| (*address, [hostname.to_string()]))),
            ..outline((app, process), &run, (image.reference.clone(), &image.config), exposure, &self.claim.state().volumes)?
        })
    }

    fn version(&self, name: &str) -> Result<versions::Version, DeploymentError> { named_version(&self.namespace, name).ok_or_else(|| self.refuse(format!("runs no version with the name {name}"))) }
}

fn readiness(keep: &Lifecycle<NonZero<u16>>, image: &ImageConfig) -> Option<Probe> {
    const INTERVAL: Duration = Duration::from_secs(2);
    match &keep.ready {
        Some(ready) => Some(Probe { check: Check::from(&ready.probe), interval: INTERVAL, .. }),
        None => check(image).map(|check| {
            let HealthConfig { timeout, retries, .. } = image.healthcheck.clone().unwrap_or_default();
            let timeout = timeout.and_then(|nanoseconds| u64::try_from(nanoseconds).ok()).filter(|nanoseconds| *nanoseconds > 0);
            let failures = retries.and_then(|retries| NonZero::new(u16::try_from(retries).ok()?));
            Probe { check, interval: INTERVAL, timeout: timeout.map_or(Duration::from_secs(30), Duration::from_nanos), failures: failures.unwrap_or(const { NonZero::new(3).unwrap() }), .. }
        }),
    }
}

fn liveness(keep: &Lifecycle<NonZero<u16>>) -> Option<Probe> {
    let live = keep.live.as_ref()?;
    let failures = NonZero::<u16>::try_from(live.failures).unwrap_or(NonZero::<u16>::MAX);
    Some(Probe { check: Check::from(&live.probe), interval: live.every.into(), delay: keep.starts_within().into(), timeout: live.within.into(), failures })
}

fn user(image: &ImageConfig) -> Option<User> {
    let stated = image.user.as_deref().unwrap_or_default();
    let (user, group) = stated.split_once(':').map_or((stated, None), |(user, group)| (user, Some(group)));
    let number = |name: &str| if matches!(name, "" | "root") { Some(0) } else { name.parse::<u32>().ok() };
    let id = number(user)?;
    Some(User { id, group: group.map_or_else(|| Some((id == 0).then_some(0)), |group| number(group).map(Some))? })
}

// --- [COPIES]

impl PodRuntime<'_> {
    pub(super) fn members(&self, on: &ComputeTarget, run: &Run<()>, (release, fits): (Uuid, &BTreeSet<Uuid>), copies: usize) -> BTreeMap<String, Member> {
        let until = until(run.keep.starts_within());
        let member = Member {
            release,
            settings: release,
            fits: fits.clone(),
            on: on.clone(),
            since: Timestamp::now(),
            copies: Copies::Counted { wanted: copies, ready: 0, until: Some(until) },
            drain: run.keep.drains_within(),
            id: None,
            ports: BTreeMap::new(),
            paths: BTreeMap::new(),
            credentials: BTreeSet::new(),
            volumes: BTreeMap::new(),
            addresses: None,
            retry: None,
            service: Service::Starting { until },
        };
        BTreeMap::from([(version(&self.namespace, &run.process, release).name().to_owned(), member)])
    }

    pub(super) async fn fitting(&self, name: Option<&String>, run: &Run<()>, release: &ReleaseVersion<'_>) -> Result<Option<usize>, DeploymentError> {
        let Some(image) = released(release, &self.cluster.clone().into()) else { return Ok(None) };
        let version = name.map_or_else(|| Ok(version(&self.namespace, &run.process, release.release)), |name| self.version(name))?;
        let program =
            Program { image, memory: run.memory.map(|memory| memory.0), millicpus: run.cpus.map(quantities::Cpus::thousandths), gpus: run.gpus, mounts: mounts(&self.claim.state().volumes, run), .. };
        Ok(version.room(&version.workload(&program)).await?.map(|room| room.copies))
    }

    pub(super) async fn find(&self, name: &str) -> Result<Option<Presence>, DeploymentError> {
        let found = self.version(name)?.observe().await?;
        let started = |pods: &[PodStatus]| pods.first().map_or_else(Timestamp::now, |pod| pod.created);
        Ok(found.map(|rollout| Presence { is_active: rollout.available > 0, started: Some(started(&rollout.pods)), id: name.to_owned() }))
    }

    pub(super) async fn run(&self, version: &Version<'_>, name: &str, member: &Member) -> Result<Resumed, DeploymentError> {
        let (running, program) = (self.version(name)?, self.program(version, Some(member.release)).await?);
        running.apply(running.workload(&program), wanted(member)).await?;
        self.resume(name, member, None).await
    }

    pub(super) async fn resume(&self, name: &str, member: &Member, until: Option<Timestamp>) -> Result<Resumed, DeploymentError> {
        let version = self.version(name)?;
        if version.observe().await?.is_some_and(|rollout| rollout.copies != u32::from(wanted(member))) {
            version.resize(wanted(member)).await?;
        }
        let (is_ready, ports) = join(version.is_ready(until), version.node_ports()).await;
        Ok(Resumed { id: name.to_owned(), ports: ports?, is_ready: is_ready? })
    }

    pub(super) async fn adopt(&self, version: &Version<'_>, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError> {
        let (running, program) = (self.version(name)?, self.program(version, Some(member.release)).await?);
        let rendered = |exposure: Exposure| running.workload(&Program { listener: program.listener.map(|listener| Listener { exposure, ..listener }), ..program.clone() });
        let current = running.workload(&program);
        let [closed, open] = [Exposure::Cluster, Exposure::Nodes].map(rendered);
        let [current_runs, closed_runs, open_runs] = [&current, &closed, &open].map(|workload| Box::pin(running.runs(workload)));
        let (is_current, was_closed, was_open) = join3(current_runs, closed_runs, open_runs).await;
        let (is_current, fits) = (is_current?, was_closed? | was_open?);
        if fits && applies && !is_current {
            running.apply(current, wanted(member)).await?;
        }
        Ok(fits)
    }

    pub(super) async fn backend(
        &self,
        name: &str,
        (port, protocol): (NonZero<u16>, traefik::Protocol),
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<Backend, DeploymentError> {
        let missing = || KubernetesError::Absent { object: ObjectName { kind: "Service".to_owned(), name: name.to_owned() } };
        let backends = self.version(name)?.backends().await?.ok_or_else(missing)?;
        Backend::clustered(name, &self.cluster, (port, protocol), &backends.nodes, places, connectivity)
    }

    pub(super) async fn discard(&self, name: &str) -> Result<(), DeploymentError> { Ok(self.version(name)?.end(Instant::now() + PATIENCE).await?) }

    // --- [TASKS]

    pub(super) async fn prepare(&self, version: &Version<'_>) -> Result<String, DeploymentError> {
        const TASK: &str = "task";
        const DIGITS: usize = 10;
        let program = service_name(&version.reference());
        let name = format!("{program}-{:.DIGITS$}", Uuid::new_v4().simple().to_string());
        let labels = self.namespace.version(program, TASK).labels();
        let workload = self.program(version, version.release()).await?.workload(&name, &labels);
        Ok(self.namespace.prepare_task(&name, workload).await?.attempt().to_string())
    }
}

pub(super) fn until(startup: quantities::Duration) -> Timestamp { after(Timestamp::now(), startup).checked_add(PROGRESS_DEADLINE).unwrap_or(Timestamp::MAX) }

fn wanted(member: &Member) -> u16 { u16::try_from(member.copies.wanted()).unwrap_or(u16::MAX) }

// --- [ATTEMPTS]

pub(super) async fn supervise(
    namespace: &Namespace,
    attempt: &str,
    limit: Option<Duration>,
    before_start: impl AsyncFnOnce() -> Result<supervision::Dispatch, DeploymentError>,
) -> Result<Outcome, DeploymentError> {
    let task = namespace.task(attempt.parse::<Attempt>()?);
    let dispatch = async || {
        Ok::<_, DeploymentError>(match before_start().await? {
            supervision::Dispatch::Start => Dispatch::Start,
            supervision::Dispatch::Retire => Dispatch::Retire,
        })
    };
    Ok(match task.supervise(Instant::now() + PROGRESS_DEADLINE, limit, dispatch).await? {
        tasks::Outcome::Exited(exit) => Outcome::Exited { timed_out: exit.cause == Some(ExitCause::TimeLimit), exit: exit.into() },
        tasks::Outcome::Refused(obstacle) => Outcome::Refused { reason: obstacle.to_string() },
        tasks::Outcome::Retired => Outcome::Retired,
        tasks::Outcome::Unknown | tasks::Outcome::Missing => Outcome::Missing,
    })
}

pub(super) async fn progress(namespace: &Namespace, attempt: &str) -> Result<Progress, DeploymentError> {
    Ok(match namespace.task(attempt.parse::<Attempt>()?).progress().await? {
        tasks::Progress::Prepared | tasks::Progress::Pending(_) => Progress::Waiting,
        tasks::Progress::Running { .. } | tasks::Progress::Ending { .. } => Progress::Running,
        tasks::Progress::Ended(tasks::Outcome::Exited(exit)) => Progress::Exited(exit.into()),
        tasks::Progress::Ended(tasks::Outcome::Refused(_) | tasks::Outcome::Retired | tasks::Outcome::Unknown | tasks::Outcome::Missing) => Progress::Missing,
    })
}

pub(super) async fn output(namespace: &Namespace, attempt: &str, lines: usize) -> Result<Option<Output>, DeploymentError> {
    let text = namespace.task(attempt.parse::<Attempt>()?).output(lines).await?;
    Ok(text.map(|text| Output { name: attempt.to_owned(), text }))
}

pub(super) async fn discard(namespace: &Namespace, attempt: &str) -> Result<(), DeploymentError> { Ok(namespace.task(attempt.parse::<Attempt>()?).remove().await?) }

impl From<tasks::Exit> for Exit {
    fn from(tasks::Exit { status, cause, .. }: tasks::Exit) -> Self { Self { status, cause: cause.map(|cause| cause.to_string()) } }
}
