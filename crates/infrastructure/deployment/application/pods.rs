use core::{convert, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use bollard::models::{HealthConfig, ImageConfig};
use futures::future::{LocalBoxFuture, join};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::api;
use zirbana::app::process::{Live, Probed, Process, UnknownPort};
use zirbana::app::source::Source;
use zirbana::declaration::Lookup;
use zirbana::errors::grouped;
use zirbana::quantities::Cpus;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_docker::containers::health::check;
use zirbana_kubernetes::program::{Exposure, File, Listener, Login, Mount, Probe, Program, Protocol, User, Workload};
use zirbana_kubernetes::tasks::{Attempt, Progress};
use zirbana_kubernetes::versions::{self, PodStatus};
use zirbana_kubernetes::{KubernetesError, Namespace, ObjectName};
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Run;
use zirbana_registry::{Client, PinnedImage};
use zirbana_reverse_proxy::traefik;
use zirbana_service_manager::runs::{Dispatch, Outcome};
use zirbana_service_manager::supervision::Stop;
use zirbana_telemetry::ServiceIdentity;

use super::image::Runnable;
use super::{Attempts, Presence, Resumed, Runtime, Version};
use crate::DeploymentError;
use crate::clusters::{claim_name, named_version, service_name, version};
use crate::containers::volumes::claims;
use crate::definition::values::Inputs;
use crate::errors::refused;
use crate::host::ownership::Component;
use crate::network::connectivity::{self, Connectivity};
use crate::network::ingress::Backend;
use crate::observation::workload;
use crate::operator::{Claimed, Operator};
use crate::state::release::ReleaseVersion;
use crate::state::replicas::{Copies, Member};
use crate::state::volumes::{StoredVolume, VolumeSource, Volumes};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct PodRuntime<'run> {
    namespace: Namespace,
    cluster: Id<{ Kind::Cluster }>,
    registry: Arc<Client>,
    origin: ServiceIdentity,
    claim: &'run Claim,
    exposed: BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'claim> Claimed<'claim> {
    pub(crate) async fn pods(&self, on: &Id<{ Kind::Cluster }>, connectivity: &Connectivity<'_>) -> Result<PodRuntime<'claim>, DeploymentError> {
        let namespace = self.namespace(on).await?;
        let processes = connectivity.placement.processes.iter().map(|run| Address::from(&run.process)).chain(connectivity.state.replicas.keys().cloned());
        let exposed = processes.filter(|process| connectivity.places(process).iter().any(|place| place.try_as_cluster_ref() != Some(on))).collect();
        Ok(PodRuntime { namespace, cluster: on.clone(), registry: self.registry()?, origin: self.origin(), claim: self.claim, exposed })
    }
}

// --- [PLANS]

impl Operator<'_> {
    pub(crate) fn unclustered(&self, placement: &Placement) -> Vec<DeploymentError> {
        let clustered = placement.processes.iter().flat_map(|run| run.on.clusters().map(move |cluster| (run, cluster)));
        let processes = clustered.flat_map(|(run, cluster)| {
            let app = self.document.apps.find(&run.process.app);
            let is_built = app.is_some_and(|app| !matches!(app.source, Source::Image(_)));
            let files = app.and_then(|app| Some((app, app.process(&run.process.process)?))).into_iter();
            let files = files.flat_map(|(app, process)| app.files.iter().filter(|(path, _)| !process.files.contains_key(*path)).chain(&process.files));
            let is_owned = |owner: &str| !owner.split(':').all(|name| matches!(name, "0" | "root"));
            let owned = files.filter_map(|(path, file)| Some((path, file.owner.as_ref()?))).find(|(_, owner)| is_owned((*owner).as_ref()));
            let reasons = [
                run.trigger.is_deferred().then(|| format!("runs on a schedule or by hand, and no command starts a process in {cluster} yet")),
                (is_built && self.repository().is_none()).then(|| format!("is built from source, and {cluster} takes its image from a registry. State `registry` in the environment")),
                (is_built && self.environment.machines.is_empty()).then(|| format!("is built from source, which takes a machine of this environment, also where it runs in {cluster}")),
                owned.map(|(path, owner)| format!("gives `{path}` to `{owner}`, and files in {cluster} belong to root and the group of the program's user. Leave out `owner`")),
            ];
            reasons.into_iter().flatten().map(|reason| refused(&run.address(), reason)).collect_vec()
        });
        let volumes = placement.resources.volumes.iter().filter(|volume| volume.on.clusters().next().is_some());
        processes.chain(volumes.filter_map(|volume| claims::requested(volume).err())).collect()
    }
}

// --- [PROGRAMS]

pub(crate) fn outline(app: &App, run: &Run<()>, image: PinnedImage, config: &ImageConfig, exposure: Exposure, volumes: &Volumes) -> Result<Program, DeploymentError> {
    let protocol = match app.process(&run.process.process).map(Process::protocol) {
        Some(api::Protocol::Http1) | None => Protocol::Http1,
        Some(api::Protocol::Http2) => Protocol::Http2,
    };
    let lasting = (!run.trigger.is_task()).then_some(run);
    let unasked = |unknown: UnknownPort| refused(&run.address(), unknown);
    let mounts = run.mounts.iter().map(|(path, volume)| {
        let source = volumes.declared(volume).map_or_else(|| VolumeSource::whole(claim_name(volumes, volume)), StoredVolume::source);
        (path.to_string(), Mount { claim: source.volume, folder: source.subpath, read_only: source.read_only })
    });
    Ok(Program {
        image,
        command: run.command(&app.source)?,
        listener: run.port.map(|port| Listener { port, protocol, exposure, drain: run.keep.drains_within().into() }),
        readiness: lasting.map(|run| readiness(run, config)).transpose().map_err(unasked)?.flatten(),
        ready_within: lasting.map(|run| run.keep.starts_within().into()),
        liveness: lasting.map(liveness).transpose().map_err(unasked)?.flatten(),
        stop: Stop { signal: run.keep.stop.signal, within: run.keep.stop.within.into() },
        user: user(config),
        memory: run.memory.map(|memory| memory.0),
        millicpus: run.cpus.map(Cpus::thousandths),
        gpus: run.gpus,
        mounts: mounts.collect(),
        ..
    })
}

fn readiness(Run { keep, port, .. }: &Run<()>, image: &ImageConfig) -> Result<Option<Probe>, UnknownPort> {
    const INTERVAL: Duration = Duration::from_secs(2);
    Ok(match &keep.ready {
        Some(ready) => Some(Probe { check: ready.probe.check(*port)?, interval: INTERVAL, .. }),
        None => check(image).map(|check| {
            let HealthConfig { timeout, retries, .. } = image.healthcheck.clone().unwrap_or_default();
            let timeout = timeout.and_then(|nanoseconds| u64::try_from(nanoseconds).ok()).filter(|nanoseconds| *nanoseconds > 0);
            let failures = retries.and_then(|retries| NonZero::new(u16::try_from(retries).ok()?));
            Probe { check, interval: INTERVAL, timeout: timeout.map_or(Duration::from_secs(30), Duration::from_nanos), failures: failures.unwrap_or(const { NonZero::new(3).unwrap() }), .. }
        }),
    })
}

fn liveness(Run { keep, port, .. }: &Run<()>) -> Result<Option<Probe>, UnknownPort> {
    let live = keep.live.as_ref().map(|Probed { probe, times: Live { every, within, failures } }| {
        let failures = NonZero::<u16>::try_from(*failures).unwrap_or(NonZero::<u16>::MAX);
        Ok(Probe { check: probe.check(*port)?, interval: (*every).into(), delay: keep.starts_within().into(), timeout: (*within).into(), failures })
    });
    live.transpose()
}

fn user(image: &ImageConfig) -> Option<User> {
    let stated = image.user.as_deref().unwrap_or_default();
    let (user, group) = stated.split_once(':').map_or((stated, None), |(user, group)| (user, Some(group)));
    let number = |name: &str| if matches!(name, "" | "root") { Some(0) } else { name.parse::<u32>().ok() };
    let id = number(user)?;
    Some(User { id, group: group.map_or_else(|| Some((id == 0).then_some(0)), |group| number(group).map(Some))? })
}

impl PodRuntime<'_> {
    async fn program(&self, version: &Version, member: Option<&Member>) -> Result<Program, DeploymentError> {
        let Version { app, run, image, inputs: Inputs { variables, files, hosts, .. }, site, .. } = version;
        let release = member.map(|member| member.release).or_else(|| version.release());
        let component = Component::Process { process: run.process.clone(), replica: None };
        let service = workload(&self.origin, Some(&component), None, release.map(|release| release.to_string()).as_deref());
        let own = version.variables(&service, release, None).into_iter().map(|(variable, value)| (variable, value.into_bytes().into()));
        let content = site.iter().map(|bytes| (Version::SITE_FILE.to_owned(), File { contents: bytes.clone().into(), .. }));
        let files = files.iter().map(|file| (file.path.clone(), File { contents: file.content.expose_secret().to_vec().into(), mode: u16::try_from(file.mode).unwrap_or(0o600) }));
        let architectures = self.registry.resolve(&image.reference.reference).await?.architectures();
        let exposure = if self.exposed.contains(&Address::from(&run.process)) { Exposure::Nodes } else { Exposure::Cluster };
        Ok(Program {
            login: self.registry.login(&image.reference).await?.as_ref().map(Login::from),
            architectures,
            variables: own.chain(variables.iter().map(|(variable, value)| (variable.clone(), value.into()))).collect(),
            files: content.chain(files).collect(),
            hosts: grouped(hosts.iter().map(|(hostname, address)| (*address, [hostname.to_string()]))),
            ..outline(app, run, image.reference.clone(), &image.config, exposure, &self.claim.state().volumes)?
        })
    }

    fn version(&self, name: &str) -> Result<versions::Version, DeploymentError> {
        named_version(&self.namespace, name).ok_or_else(|| refused(&(&self.cluster).into(), format!("runs no version with the name {name}")))
    }
}

// --- [COPIES]

#[async_trait(?Send)]
impl Runtime for PodRuntime<'_> {
    fn target(&self) -> Option<ComputeTarget> { Some(self.cluster.clone().into()) }

    fn attempts(&self) -> &dyn Attempts { &self.namespace }

    fn probe(&self) -> connectivity::Probe<'_> { connectivity::Probe::Pod }

    async fn image(&self, release: &ReleaseVersion<'_>) -> Result<Option<Runnable>, DeploymentError> {
        let Some(image) = release.published(&self.cluster.clone().into()) else { return Ok(None) };
        Runnable::published(&self.registry, &image.reference).await.map(Some)
    }

    async fn create(&self, version: &Version, copy: Option<(&str, &Member)>) -> Result<String, DeploymentError> {
        const DIGITS: usize = 10;
        let program = self.program(version, copy.map(|(_, member)| member)).await?;
        let Some((name, member)) = copy else {
            let process = service_name(&version.run.process);
            let name = format!("{process}-{:.DIGITS$}", Uuid::new_v4().simple().to_string());
            let workload = program.workload(&name, &self.namespace.version(process, "task").labels());
            return Ok(self.namespace.prepare_task(workload).await?.attempt.to_string());
        };
        let running = self.version(name)?;
        running.apply(running.workload(&program), wanted(member)).await?;
        Ok(name.to_owned())
    }

    fn draw(&self, run: &Run<()>, release: Uuid, copies: usize, _: &BTreeSet<NonZero<u16>>, _: &Snapshot) -> Vec<(String, Member)> {
        let counted = Copies { wanted: copies, ready: 0, .. };
        let name = version(&self.namespace, &run.process, release).name;
        vec![(name, Member::starting(run, release, self.cluster.clone().into(), counted, BTreeMap::new()))]
    }

    async fn room(&self, copy: Option<&String>, run: &Run<()>, release: &ReleaseVersion<'_>) -> Result<Option<usize>, DeploymentError> {
        let Some(image) = release.published(&self.cluster.clone().into()) else { return Ok(None) };
        let version = copy.map_or_else(|| Ok(version(&self.namespace, &run.process, release.release)), |name| self.version(name))?;
        let program = outline(&release.contents.app, run, image, &ImageConfig::default(), Exposure::Cluster, &self.claim.state().volumes)?;
        Ok(version.room(&version.workload(&program)).await?.map(|room| room.copies))
    }

    async fn find(&self, copy: &str) -> Result<Option<Presence>, DeploymentError> {
        let rollout = self.version(copy)?.observe().await?;
        let started = |pods: &[PodStatus]| pods.first().map_or_else(Timestamp::now, |pod| pod.created);
        Ok(rollout.map(|rollout| Presence { is_active: rollout.available > 0, started: Some(started(&rollout.pods)), id: copy.to_owned() }))
    }

    async fn resume(&self, copy: &str, member: &Member, until: Option<Timestamp>) -> Result<Resumed, DeploymentError> {
        let version = self.version(copy)?;
        version.resize(wanted(member)).await?;
        let (is_ready, ports) = join(version.is_ready(until), version.node_ports()).await;
        Ok(Resumed { id: copy.to_owned(), ports: ports?, is_ready: is_ready? })
    }

    async fn adopt(&self, version: &Version, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError> {
        let (running, program) = (self.version(name)?, self.program(version, Some(member)).await?);
        let (current, rollout) = (running.workload(&program), running.observe().await?);
        let runs = |workload: &Workload| rollout.as_ref().is_some_and(|rollout| rollout.runs(workload));
        if runs(&current) {
            return Ok(true);
        }
        let turned = |listener: Listener| Listener { exposure: if listener.exposure == Exposure::Cluster { Exposure::Nodes } else { Exposure::Cluster }, ..listener };
        let fits = runs(&running.workload(&Program { listener: program.listener.map(turned), ..program }));
        if fits && applies {
            running.apply(current, wanted(member)).await?;
        }
        Ok(fits)
    }

    async fn backend(&self, copy: &str, listener: (NonZero<u16>, traefik::Protocol), places: &BTreeSet<ComputeTarget>, connectivity: &Connectivity<'_>) -> Result<Backend, DeploymentError> {
        let missing = || KubernetesError::Absent { object: ObjectName { kind: "Service".to_owned(), name: copy.to_owned() } };
        let backends = self.version(copy)?.backends().await?.ok_or_else(missing)?;
        Backend::clustered(copy, &self.cluster, listener, &backends.nodes, places, connectivity)
    }

    async fn discard(&self, copy: &str) -> Result<(), DeploymentError> {
        const PATIENCE: Duration = Duration::from_secs(30);
        Ok(self.version(copy)?.end(Instant::now() + PATIENCE).await?)
    }
}

fn wanted(member: &Member) -> u16 { u16::try_from(member.copies.wanted).unwrap_or(u16::MAX) }

// --- [ATTEMPTS]

#[async_trait(?Send)]
impl Attempts for Namespace {
    async fn supervise(&self, attempt: &str, limit: Option<Duration>, before_start: LocalBoxFuture<'_, Result<Dispatch, DeploymentError>>) -> Result<Outcome, DeploymentError> {
        let deadline = Instant::now() + Copies::PROGRESS_DEADLINE;
        Ok(self.task(attempt.parse::<Attempt>()?).supervise(deadline, limit, async || before_start.await).await?.map(convert::identity, |obstacle| obstacle.to_string()))
    }

    async fn outcome(&self, attempt: &str) -> Result<Option<Outcome>, DeploymentError> {
        Ok(match self.task(attempt.parse::<Attempt>()?).progress().await? {
            Progress::Prepared | Progress::Pending(_) | Progress::Failed(_) | Progress::Running { .. } | Progress::Ending { .. } | Progress::Silent { .. } => None,
            Progress::Ended(outcome) => Some(outcome.map(convert::identity, |obstacle| obstacle.to_string())),
        })
    }

    async fn output(&self, attempt: &str, lines: usize) -> Result<Option<String>, DeploymentError> { Ok(self.task(attempt.parse::<Attempt>()?).output(lines).await?) }

    async fn discard(&self, attempt: &str) -> Result<(), DeploymentError> { Ok(self.task(attempt.parse::<Attempt>()?).remove().await?) }
}
