use core::cell::RefCell;
use core::mem::DropGuard;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::task::Poll;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::{error::Report, io, panic::resume_unwind, rc::Rc};

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ExecConfig, ExecInspectResponse, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join_all};
use futures::stream::{FuturesUnordered, select_all};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use reqwest::{Client, redirect::Policy};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use sd_notify::{NotifyState, notify, watchdog_enabled};
use serde::de::{IntoDeserializer, value};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::LocalSet;
use tokio::time::{Instant, MissedTickBehavior, interval, interval_at, sleep, timeout};
use tokio_util::task::JoinMap;
use zirbana::app::process::{Lifecycle, Live, Liveness, Ready};
use zirbana::daemon::{HostDuty, Readiness};
use zirbana::decoding::read;
use zirbana::reference::{Id, Kind};
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::attachment::Attached;
use zirbana_docker::containers::events::Action;
use zirbana_docker::containers::{self, Container, StartFailure, health};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Project};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::placement::Placement;
use zirbana_service_manager::supervision::{self, Check, Restart, Scope, Stop};
use zirbana_service_manager::{ActiveState, Control, ProcessState, Service, ServiceId, ServiceManager, Trigger, grpc_health};

use super::daemons::{manager, service_prefix, settings_path, unit_place};
use crate::containers::volumes::shared::Assigned;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{Component, NAMESPACE, WorkloadLabel, ingress_project, labelled};
use crate::host::paths::{EngineHome, Location};
use crate::network::ingress::served;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROBES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LivenessProbe {
    question: Question,
    every: Duration,
    within: Duration,
    failures: NonZero<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Question {
    Check(Check),
    Response(NonZero<u16>),
}

impl LivenessProbe {
    #[must_use]
    pub const fn routed(port: NonZero<u16>, every: Duration, within: Duration) -> Self { Self { question: Question::Response(port), every, within, failures: <Live>::FAILURES } }
}

impl From<&Live<NonZero<u16>>> for LivenessProbe {
    fn from(Live { probe, every, within, failures }: &Live<NonZero<u16>>) -> Self {
        Self { question: Question::Check(probe.into()), every: (*every).into(), within: (*within).into(), failures: *failures }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Probes {
    pub liveness: LivenessProbe,
    pub readiness: health::Probe,
}

impl Probes {
    pub(crate) fn recorded(labels: Option<&HashMap<String, String>>) -> Result<Option<Self>, DeploymentError> {
        let Some(liveness) = labelled(labels, WorkloadLabel::Liveness) else { return Ok(None) };
        let readiness = labelled(labels, Label::Readiness).map(|recorded| read(recorded.as_bytes())).transpose()?;
        Ok(Some(Self { liveness: read(liveness.as_bytes())?, readiness: readiness.unwrap_or_default() }))
    }

    fn question(&self, state: State) -> Question {
        match (state.stage, &self.readiness.check) {
            (Stage::Starting { .. }, Some(check)) => Question::Check(check.clone()),
            (Stage::Starting { .. }, None) | (Stage::Serving { .. }, _) => self.liveness.question.clone(),
        }
    }

    #[must_use]
    pub fn started(&self, state: State, now: Instant) -> State {
        const LONGEST: Duration = Duration::from_mins(5);
        let within = self.readiness.within;
        let patience = within.saturating_mul(2_u32.saturating_pow(state.restarts.saturating_sub(1))).min(within.max(LONGEST));
        State { stage: Stage::Starting { until: now + patience }, ..state }
    }

    #[must_use]
    pub fn restarted(&self, state: State, now: Instant) -> State { self.started(State { restarts: state.restarts.saturating_add(1), ..state }, now) }

    #[must_use]
    pub const fn is_hung(&self, state: State) -> bool { matches!(state.stage, Stage::Serving { failures } if failures >= self.liveness.failures.get()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub stage: Stage,
    pub has_passed: bool,
    pub restarts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Starting { until: Instant },
    Serving { failures: u32 },
}

impl State {
    #[must_use]
    pub fn judged(self, passes: bool, now: Instant) -> Self {
        match (self.stage, passes) {
            (Stage::Starting { until }, false) if now < until => self,
            (Stage::Starting { .. }, _) => Self { stage: Stage::Serving { failures: 0 }, ..self },
            (Stage::Serving { .. }, true) => Self { stage: Stage::Serving { failures: 0 }, has_passed: true, restarts: 0 },
            (Stage::Serving { failures }, false) => Self { stage: Stage::Serving { failures: failures.saturating_add(self.has_passed.into()) }, ..self },
        }
    }

    #[must_use]
    pub fn is_returning(self, now: Instant) -> bool { self.restarts == 1 && matches!(self.stage, Stage::Starting { until } if now < until) }
}

// --- [PROGRAMS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Workload {
    Container(String),
    Service(String),
}

impl Workload {
    const fn key(&self) -> &String {
        match self {
            Self::Container(key) | Self::Service(key) => key,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Start {
    At(Timestamp),
    Process(NonZero<u32>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Program {
    name: String,
    component: Option<Component>,
    start: Start,
    address: Option<IpAddr>,
}

impl Program {
    fn authority(&self, port: NonZero<u16>) -> String { self.address.map_or_else(|| format!("localhost:{port}"), |address| SocketAddr::new(address, port.get()).to_string()) }
}

#[derive(Debug, Clone)]
struct Watched {
    program: Option<Program>,
    state: State,
}

// --- [SETTINGS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Settings {
    pub(crate) project: String,
    pub(crate) services: BTreeMap<String, SupervisedService>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) volumes: BTreeMap<PathBuf, Assigned>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct SupervisedService {
    user: Option<String>,
    pub(crate) probes: Probes,
}

impl Settings {
    pub(crate) fn new(project: &Project, placement: &Placement, machine: &Id<{ Kind::Machine }>) -> Option<Self> {
        let resources = &placement.resources;
        let services = resources.daemons.iter().filter(|daemon| daemon.on == *machine).filter_map(|daemon| {
            let Some(Liveness::Probe(live)) = &daemon.keep.live else { return None };
            let readiness = match &daemon.keep.ready {
                Some(Readiness::Probe(Ready { probe, within })) => health::Probe { check: Some(probe.into()), within: (*within).into(), .. },
                Some(Readiness::Notify) | None => health::Probe { within: Ready::within().into(), .. },
            };
            let service = SupervisedService { user: daemon.user.as_ref().map(ToString::to_string), probes: Probes { liveness: live.into(), readiness } };
            Some((format!("{}{}", service_prefix(project), daemon.id.name()), service))
        });
        let services = services.collect::<BTreeMap<_, _>>();
        let containers = resources.containers.iter().filter(|container| container.on == *machine).map(|container| &container.keep);
        let mut programs = containers.chain(placement.runs_on(machine).map(|(run, _)| &run.keep));
        let mut routed = placement.routes.iter().filter_map(|route| served(placement, route.route.target.declared()?));
        let is_needed = !services.is_empty()
            || programs.any(|keep| keep.live.is_some())
            || routed.any(|(machines, _)| machines.contains(&machine))
            || placement.entrances.contains(machine) && !placement.routes.is_empty()
            || resources.volumes.iter().any(|volume| volume.storage.is_some() && volume.on.iter().any(|on| on.try_as_machine_ref() == Some(machine)));
        is_needed.then(|| Self { project: project.name.clone(), services, volumes: BTreeMap::new() })
    }

    pub(crate) fn service(&self, project: &Project, version: &str) -> Result<Service, DeploymentError> {
        const LONGEST_TURN: Duration = Duration::from_mins(1);
        let unit = self.unit(unit_place(project, HostDuty::Supervisor), &EngineHome::System.path(Location::Engine { version }))?;
        Ok(Service { trigger: Trigger::Continuous { restart: Restart::Always, watchdog: Some(LONGEST_TURN), .. }, ..unit })
    }
}

impl Duty for Settings {
    const NAME: &'static str = HostDuty::Supervisor.into_str();

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let supervisor = Rc::new(Supervisor::open(self).await?);
        let serving = run.serve(async || {
            supervisor.supervise().await;
            Ok(())
        });
        LocalSet::new().run_until(serving).await
    }
}

// --- [RECORDS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Records(BTreeMap<String, Supervised>);

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Supervised {
    pub(crate) name: String,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub(crate) component: Option<Component>,
    pub(crate) restarts: u32,
    passed: LivenessProbe,
    last: Option<Restarted>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Restarted {
    at: Timestamp,
    start: Start,
    reason: String,
}

impl Records {
    fn path(project: &Project) -> PathBuf { settings_path(project, "programs") }

    pub(crate) async fn read(machine: &Machine, project: &Project) -> Result<Self, DeploymentError> {
        let recorded = machine.root().read(&Self::path(project)).await?;
        let decoded = recorded.map(|recorded| read(&recorded)).transpose();
        Ok(decoded.inspect_err(|error| tracing::warn!(error = %Report::new(error), "nobody can read what the supervisor recorded, so it begins anew")).ok().flatten().unwrap_or_default())
    }

    async fn write(&self, project: &Project) -> Result<(), DeploymentError> {
        let content = Content::file(serde_json::to_vec(self)?, 0o600);
        Machine::LOCAL.root().place([(Self::path(project), content)]).await?;
        Ok(())
    }

    fn pass(&mut self, workload: &Workload, Program { name, component, .. }: &Program, probe: &LivenessProbe) {
        let program = Supervised { name: name.clone(), component: component.clone(), restarts: 0, passed: probe.clone(), last: None };
        self.0.entry(workload.key().clone()).or_insert(program).passed = probe.clone();
    }

    fn restarted(&mut self, workload: &Workload, restarted: Restarted) {
        self.0.entry(workload.key().clone()).and_modify(|program| {
            program.restarts = program.restarts.saturating_add(1);
            program.last = Some(restarted);
        });
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Supervised> { self.0.values() }

    pub(crate) fn restarts(&self, key: &str) -> u32 { self.0.get(key).map_or(0, |program| program.restarts) }

    fn has_passed(&self, key: &str, probe: &LivenessProbe) -> bool { self.0.get(key).is_some_and(|program| program.passed == *probe) }

    pub(crate) fn note(&self, (key, name): (&str, &str), (start, since): (Start, Option<Timestamp>), probes: Option<&Probes>) -> Option<String> {
        let recorded = self.0.get(key).and_then(|program| Some((program.restarts, program.last.as_ref().filter(|last| last.start == start)?)));
        let is_unproven = |Probes { liveness, readiness }: &&Probes| {
            let age = since.and_then(|since| Duration::try_from(Timestamp::now().duration_since(since)).ok());
            !self.has_passed(key, liveness) && age.is_some_and(|age| age > readiness.within + liveness.every)
        };
        recorded.map(|(restarts, Restarted { at, reason, .. })| format!("{name} hung and was restarted by its machine at {at}, as {reason}. Restarts so far: {restarts}")).or_else(|| {
            let probe = probes.filter(is_unproven)?;
            Some(format!("{name} has not passed its liveness probe once, so its machine leaves it running when it hangs. The probe asks every {:?}", probe.liveness.every))
        })
    }
}

// --- [SUPERVISOR]

enum Change {
    Listed(BTreeSet<String>),
    Changed(String),
    Stopped(String),
    Removed(String),
}

struct Supervisor {
    docker: Docker,
    manager: ServiceManager,
    http: Client,
    projects: NEVec<Project>,
    services: BTreeMap<String, SupervisedService>,
    volumes: BTreeMap<PathBuf, Assigned>,
    programs: RefCell<BTreeMap<Workload, Watched>>,
    records: watch::Sender<Records>,
}

impl Supervisor {
    const PAUSE: Duration = Duration::from_secs(5);

    async fn open(Settings { project, services, volumes }: Settings) -> Result<Self, DeploymentError> {
        let project = Project::new(NAMESPACE, project);
        let entrance = Some(ingress_project(&project).into_owned()).filter(|entrance| *entrance != project);
        let http = Client::builder().no_proxy().redirect(Policy::none()).pool_max_idle_per_host(0).build();
        let records = watch::Sender::new(Records::read(&Machine::LOCAL, &project).await?);
        Ok(Self {
            docker: Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?,
            manager: manager(Machine::LOCAL, &EngineHome::System.path(Location::Data)),
            http: http.map_err(|error| DeploymentError::foreign(FailureClass::Unavailable, error))?,
            projects: NEVec::from((project, entrance.into_iter().collect())),
            services,
            volumes,
            programs: RefCell::default(),
            records,
        })
    }

    async fn supervise(self: Rc<Self>) {
        let watch = |watches: &mut JoinMap<Workload, Option<String>>, workload: Workload| watches.spawn_local(workload.clone(), Rc::clone(&self).watch(workload));
        let mut watches = JoinMap::new();
        self.services.keys().for_each(|name| watch(&mut watches, Workload::Service(name.clone())));
        let (mut changes, mut recording) = (pin!(self.changes()), pin!(self.record()));
        let mut restarting = FuturesUnordered::new();
        let mut clock = watchdog_enabled().map(|limit| interval(limit / 2));
        let mut ticks = pin!(stream::poll_fn(|context| clock.as_mut().map_or(Poll::Pending, |clock| clock.poll_tick(context).map(Some))));
        loop {
            tokio::select! {
                Some(_) = ticks.next() => (),
                () = &mut recording => (),
                Some(change) = changes.next() => match change {
                    Change::Listed(ids) => {
                        watches.abort_matching(|workload| matches!(workload, Workload::Container(_)));
                        self.retain(|key| ids.contains(key) || self.services.contains_key(key));
                        ids.into_iter().for_each(|id| watch(&mut watches, Workload::Container(id)));
                    }
                    Change::Changed(id) => watch(&mut watches, Workload::Container(id)),
                    Change::Stopped(id) => _ = watches.abort(&Workload::Container(id)),
                    Change::Removed(id) => {
                        self.retain(|key| *key != id);
                        _ = watches.abort(&Workload::Container(id));
                    }
                },
                Some((workload, watched)) = watches.join_next() => match watched {
                    Ok(Some(reason)) => restarting.push(self.restart(workload, reason)),
                    Err(ended) if ended.is_panic() => resume_unwind(ended.into_panic()),
                    Ok(None) | Err(_) => (),
                },
                Some(workload) = restarting.next() => watch(&mut watches, workload),
            }
            if let Err(error) = notify(&[NotifyState::Watchdog]) {
                tracing::warn!(%error, "systemd did not take the notification of a finished turn");
            }
        }
    }

    fn retain(&self, is_present: impl Fn(&String) -> bool) {
        self.programs.borrow_mut().retain(|workload, _| is_present(workload.key()));
        self.records.send_if_modified(|Records(programs)| programs.extract_if(.., |key, _| !is_present(key)).count() > 0);
    }

    async fn record(&self) {
        let mut records = self.records.subscribe();
        while records.changed().await.is_ok() {
            let current = records.borrow_and_update().clone();
            if let Err(error) = current.write(self.projects.first()).await {
                tracing::warn!(error = %Report::new(&error), "could not record which programs were restarted");
            }
        }
    }

    // --- [CONTAINERS]

    fn changes(&self) -> impl Stream<Item = Change> {
        let subscriptions = stream::repeat(()).map(move |()| stream::once(self.subscribed()).try_flatten()).flatten();
        subscriptions.filter_map(async |change| match change {
            Ok(change) => Some(change),
            Err(error) => {
                tracing::warn!(error = %Report::new(&error), "Docker stopped telling which containers start and end, so they are listed again");
                sleep(Self::PAUSE).await;
                None
            }
        })
    }

    async fn subscribed(&self) -> Result<impl Stream<Item = Result<Change, DockerError>>, DockerError> {
        let listed = join_all(self.projects.iter().map(|project| self.docker.project_containers(project))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let ids = listed.into_iter().flatten().filter_map(|summary| summary.id).collect();
        let events = select_all(self.projects.iter().map(|project| self.docker.events(project, Timestamp::UNIX_EPOCH).boxed()));
        let events = events.try_filter_map(async |event| {
            Ok(match event.action {
                Action::Started | Action::Updated | Action::Exited { .. } => Some(Change::Changed(event.id)),
                Action::Signalled => Some(Change::Stopped(event.id)),
                Action::Removed => Some(Change::Removed(event.id)),
                Action::Created | Action::OutOfMemory | Action::Healthy | Action::Unhealthy | Action::Paused | Action::Resumed => None,
            })
        });
        Ok(stream::iter([Ok(Change::Listed(ids))]).chain(events))
    }

    async fn current(&self, id: &str) -> Result<Option<Container>, DockerError> {
        let listed = self.docker.containers(HashMap::from([("id".to_owned(), vec![id.to_owned()])])).await?;
        let current = listed.iter().find(|summary| self.projects.iter().any(|project| project.runs_currently(summary)));
        let container = OptionFuture::from(current.map(|_| self.docker.container(id))).await.transpose()?.flatten();
        Ok(container.filter(|container| {
            let policy = container.inspection.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
            matches!(policy, Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED))
        }))
    }

    async fn start_late(&self, id: &str) -> Result<Option<Container>, DockerError> {
        let mut pauses = ExponentialBuilder::default().with_min_delay(Duration::from_secs(1)).with_max_delay(Duration::from_secs(32)).without_max_times().build();
        loop {
            match self.current(id).await? {
                Some(container @ Container { state: containers::State::Created | containers::State::Refused(_) | containers::State::Exited(_), .. }) if container.start_failure().is_some() =>
                    match self.launch(id, container.start_failure()).await {
                        Ok(true) => tracing::info!(container = container.name, "started a container after its disk or network came"),
                        Ok(false) => tracing::info!(container = container.name, "a container stays down, as another machine has its volume"),
                        Err(error) => tracing::warn!(container = container.name, error = %Report::new(&error), "a container still waits for its disk or network"),
                    },
                Some(Container { state: containers::State::Restarting(_), .. }) => (),
                settled => break Ok(settled),
            }
            sleep(pauses.next().unwrap_or_default()).await;
        }
    }

    async fn launch(&self, id: &str, failure: Option<StartFailure>) -> Result<bool, DeploymentError> {
        let missing = if let Some(StartFailure::Volume { device }) = failure { self.volumes.get(&device) } else { None };
        let launching = async { Ok::<_, DeploymentError>(self.docker.launch(id).await.map(drop)?) };
        let Some(volume) = missing else { return launching.await.map(|()| true) };
        let started = volume.while_here(&Machine::LOCAL, launching).await;
        let stopping = OptionFuture::from(started.is_err().then(|| self.docker.stop(id))).await;
        stopping
            .into_iter()
            .filter_map(Result::err)
            .for_each(|error| tracing::warn!(container = id, error = %Report::new(&error), "could not end a container whose volume may belong to another machine"));
        started.map(|started| started.is_some())
    }

    // --- [LIVENESS]

    async fn watch(self: Rc<Self>, workload: Workload) -> Option<String> {
        loop {
            let probes = match &workload {
                Workload::Service(name) => Ok(self.services.get(name).map(|service| service.probes.clone())),
                Workload::Container(id) => self
                    .start_late(id)
                    .await
                    .map_err(DeploymentError::from)
                    .and_then(|container| Probes::recorded(container.as_ref().filter(|container| container.is_active()).and_then(Container::labels))),
            };
            let watching = async { OptionFuture::from(probes?.map(async |probes| self.until_hung(&workload, &probes).await)).await.transpose() };
            match watching.await {
                Ok(hung) => break hung,
                Err(error) => tracing::warn!(?workload, error = %Report::new(&error), "could not watch a program"),
            }
            sleep(Self::PAUSE).await;
        }
    }

    async fn until_hung(&self, workload: &Workload, probes: &Probes) -> Result<String, DeploymentError> {
        let LivenessProbe { every, within, failures, .. } = probes.liveness;
        let mut ticks = interval_at(Instant::now() + every, every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let Watched { mut program, mut state } = self.follow(workload, probes).await?;
        loop {
            ticks.tick().await;
            let question = probes.question(state);
            let asking = program.as_ref().map(async |program| timeout(within, self.ask(workload, program, &question)).await);
            let answer = OptionFuture::from(asking).await.and_then(|answer| answer.unwrap_or_else(|_| Some(Err("it gave no answer in time".to_owned()))));
            if !matches!(answer, Some(Ok(()))) {
                let current = self.follow(workload, probes).await?;
                if current.program != program {
                    Watched { program, state } = current;
                    continue;
                }
            }
            let (Some(program), Some(answer)) = (&program, answer) else { continue };
            let (now, former) = (Instant::now(), state);
            state = former.judged(answer.is_ok(), now);
            if state.has_passed && !former.has_passed {
                self.records.send_modify(|records| records.pass(workload, program, &probes.liveness));
            }
            let is_alone = self.programs.borrow().iter().all(|(other, watched)| other == workload || !watched.state.is_returning(now));
            let hung = answer.err().filter(|_| is_alone && probes.is_hung(state));
            state = if hung.is_some() { probes.restarted(state, now) } else { state };
            self.programs.borrow_mut().entry(workload.clone()).and_modify(|watched| watched.state = state);
            if let Some(failure) = hung {
                break Ok(format!("{failures} liveness probes in a row failed, the last one as {failure}"));
            }
        }
    }

    async fn follow(&self, workload: &Workload, probes: &Probes) -> Result<Watched, DeploymentError> {
        let program = self.observe(workload).await?;
        let mut programs = self.programs.borrow_mut();
        let watched = programs.entry(workload.clone()).or_insert_with(|| {
            let has_passed = self.records.borrow().has_passed(workload.key(), &probes.liveness);
            Watched { program: None, state: State { stage: Stage::Serving { failures: 0 }, has_passed, restarts: 0 } }
        });
        if watched.program != program {
            *watched = Watched { program, state: probes.started(watched.state, Instant::now()) };
        }
        Ok(watched.clone())
    }

    async fn observe(&self, workload: &Workload) -> Result<Option<Program>, DeploymentError> {
        Ok(match workload {
            Workload::Container(id) => self.current(id).await?.filter(Container::is_running).and_then(|container| {
                let address = self.projects.iter().flat_map(|project| container.addresses(&project.network().name)).next();
                let (component, start) = (Component::read(container.labels()), Start::At(container.started?));
                Some(Program { name: container.name, component, start, address })
            }),
            Workload::Service(name) => self.manager.status(&ServiceId::new(name.clone(), Scope::System)).await?.and_then(|status| match (status.active, status.process) {
                (Some(ActiveState::Active | ActiveState::Reloading), ProcessState::Running { pid }) => Some(Program { name: name.clone(), component: None, start: Start::Process(pid), address: None }),
                _ => None,
            }),
        })
    }

    async fn ask(&self, workload: &Workload, program: &Program, question: &Question) -> Option<Result<(), String>> {
        const PING: &[u8] = b"OPTIONS * HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let connect = async |port: &NonZero<u16>| TcpStream::connect(program.authority(*port)).await;
        let answered = match question {
            Question::Response(port) => {
                let mut stream = connect(port).await.ok()?;
                if stream.write_all(PING).await.is_ok() {
                    drop(stream.read_u8().await);
                }
                Ok(())
            }
            Question::Check(Check::Tcp(port)) => connect(port).await.map(drop).map_err(said),
            Question::Check(Check::Http { port, path }) => {
                let answer = self.http.get(format!("http://{}{path}", program.authority(*port))).send().await;
                answer.and_then(reqwest::Response::error_for_status).map(drop).map_err(said)
            }
            Question::Check(Check::Grpc { port, service }) => match connect(port).await {
                Ok(stream) => grpc_health(stream, service.as_deref()).await.map_err(said),
                Err(refused) => Err(said(refused)),
            },
            Question::Check(Check::Command(words)) => match workload {
                Workload::Container(id) => self.execute(id, words).await,
                Workload::Service(name) => {
                    let user = self.services.get(name).and_then(|service| service.user.as_deref());
                    let login = user.iter().flat_map(|&user| ["runuser", "--user", user, "--"]);
                    Machine::LOCAL.root().exec(login.chain(words.iter().map(String::as_str))).await.map(drop).map_err(said)
                }
            },
        };
        Some(answered)
    }

    async fn execute(&self, container: &str, words: &NEVec<String>) -> Result<(), String> {
        let config = ExecConfig { cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() };
        let Attached { id, output, .. } = self.docker.attach_exec(container, config).await.map_err(said)?;
        let command = DropGuard::new((self.docker.clone(), id), |(docker, id)| drop(tokio::spawn(async move { kill_command(&docker, &id).await })));
        output.for_each(async |_| ()).await;
        let status = self.docker.exit_status(&command.1).await.map_err(said)?;
        drop(DropGuard::dismiss(command));
        (status == 0).ok_or_else(|| format!("`{}` exited with {status}", words.first()))
    }

    // --- [RESTARTS]

    async fn restart(&self, workload: Workload, reason: String) -> Workload {
        let restarting = async {
            match &workload {
                Workload::Service(name) => self.manager.control(&ServiceId::new(name.clone(), Scope::System), Control::TryRestart).await?,
                Workload::Container(id) => self.end(id).await?,
            }
            self.observe(&workload).await
        };
        match restarting.await {
            Ok(Some(Program { name, start, .. })) => {
                tracing::warn!(program = name, %reason, "restarted a program that hangs");
                self.records.send_modify(|records| records.restarted(&workload, Restarted { at: Timestamp::now(), start, reason }));
            }
            Ok(None) => tracing::warn!(?workload, %reason, "a program that hangs stays down, as somebody stopped it"),
            Err(error) => tracing::warn!(?workload, %reason, error = %Report::new(&error), "could not restart a program that hangs"),
        }
        workload
    }

    async fn end(&self, id: &str) -> Result<(), DeploymentError> {
        let Some(container) = self.current(id).await?.filter(Container::is_running) else { return Ok(()) };
        let config = container.inspection.config.as_ref();
        let stop = config.and_then(|config| stop_signal(config.stop_signal.as_deref()?)).unwrap_or(Signal::TERM);
        let grace = container.stop_timeout().unwrap_or(<Stop>::GRACE);
        send(&container, stop)?;
        match timeout(grace, self.replaced(&container)).await {
            Ok(replaced) => Ok(replaced?),
            Err(_) => {
                let still = self.docker.container(id).await?.filter(|current| current.is_running() && current.started == container.started);
                still.map_or(Ok(()), |still| send(&still, Signal::KILL))?;
                Ok(self.replaced(&container).await?)
            }
        }
    }

    async fn replaced(&self, former: &Container) -> Result<(), DockerError> {
        const PAUSE: Duration = Duration::from_millis(100);
        while self.docker.container(&former.id).await?.is_some_and(|current| current.is_active() && !(current.is_running() && current.started != former.started)) {
            sleep(PAUSE).await;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(crate) fn mark(spec: &mut ContainerSpec, keep: &Lifecycle<NonZero<u16>>, routed: Option<LivenessProbe>) -> Result<(), DeploymentError> {
    let probe = keep.live.as_ref().map(LivenessProbe::from).or(routed);
    let probe = probe.map(|probe| serde_json::to_string(&probe)).transpose()?;
    spec.body.labels.get_or_insert_default().extend(probe.map(|probe| (NAMESPACE.key(WorkloadLabel::Liveness), probe)));
    Ok(())
}

pub(crate) fn keep_probe_of_route(spec: &mut ContainerSpec, held: Option<&HashMap<String, String>>) {
    let asked = labelled(held, WorkloadLabel::Liveness).filter(|probe| read::<LivenessProbe>(probe.as_bytes()).is_ok_and(|probe| matches!(probe.question, Question::Response(_))));
    if let Some(probe) = asked {
        _ = spec.body.labels.get_or_insert_default().entry(NAMESPACE.key(WorkloadLabel::Liveness)).or_insert_with(|| probe.to_owned());
    }
}

// --- [SIGNALS]

fn stop_signal(name: &str) -> Option<Signal> {
    let name: value::StrDeserializer<'_, value::Error> = name.strip_prefix("SIG").unwrap_or(name).into_deserializer();
    Signal::from_named_raw(supervision::Signal::deserialize(name).ok()? as i32)
}

fn send(container: &Container, signal: Signal) -> Result<(), DeploymentError> {
    let process = container.inspection.state.as_ref().and_then(|state| Pid::from_raw(i32::try_from(state.pid?).ok()?));
    match process.map(|process| kill_process(process, signal)) {
        None | Some(Ok(()) | Err(Errno::SRCH)) => Ok(()),
        Some(Err(error)) => Err(io::Error::from(error).into()),
    }
}

async fn kill_command(docker: &Docker, command: &str) {
    let Ok(ExecInspectResponse { running: Some(true), pid: Some(leader), .. }) = docker.api().inspect_exec(command).await else { return };
    let leader = i32::try_from(leader).ok().and_then(Pid::from_raw);
    if let Some(Err(error)) = leader.map(|leader| kill_process_group(leader, Signal::KILL)) {
        tracing::warn!(command, %error, "a liveness probe that took too long still runs");
    }
}

fn said(error: impl core::error::Error) -> String { Report::new(error).to_string() }

// --- [SUPERVISION]
