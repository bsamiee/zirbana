use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator};
use oci_spec::image::Digest;
use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::time::sleep;
use zirbana::app::App;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::Docker;
use zirbana_docker::projects::Observation;
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::Deploying;
use super::hosts::{self, Host};
use crate::DeploymentError;
use crate::application::configuration::{self, Configuration};
use crate::application::container::{Mode, Workload, process_name};
use crate::application::image::{Engine, Runnable};
use crate::application::process::Launch;
use crate::application::task::{Attempt, Task};
use crate::application::{AppHost, Runtime};
use crate::ingress::{self, Backend, Gateway, Ingress, Publication, Published, ROUTES, dns, origin, publications, routed};
use crate::network::connectivity::Connectivity;
use crate::release::{Contents, Replica, Running, is_resumed};
use crate::state::{Claim, Snapshot};
use crate::storage::refused;
use crate::suppliers::expected;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct ReleaseRecord {
    pub address: Address,
    pub action: Action,
    pub work: Value,
    is_protected: bool,
    standing: Running,
    running: tokio::sync::Mutex<Running>,
}

impl ReleaseRecord {
    pub(super) fn new(app: &Address, contents: Option<&Contents>, is_protected: bool, state: &Snapshot) -> Result<Self, DeploymentError> {
        let address = app.child(Segment::Release);
        let record = state.record(&address);
        let open = record.map(|record| is_resumed(record, contents)).transpose()?.unwrap_or_default().then(|| record.and_then(Record::open)).flatten();
        let standing = record.and_then(|record| record.standing.as_ref()).map(Running::read).transpose()?.flatten();
        let action = match (contents, &standing) {
            (None, _) => Action::Remove,
            (Some(_), None) => Action::Create,
            (Some(_), Some(_)) => Action::Update,
        };
        let (work, standing) = (contents.map(serde_json::to_value).transpose()?.unwrap_or_default(), standing.unwrap_or_default());
        let running = open.map(Running::read).transpose()?.flatten().unwrap_or_else(|| standing.clone());
        Ok(Self { address, action, work, is_protected, standing, running: running.into() })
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

    pub(super) async fn complete(&self, claim: &Claim, outputs: Outputs) -> Result<(), DeploymentError> {
        let receipt = serde_json::to_value(&*self.running.lock().await)?;
        let settling = claim.record(&self.address, |held| {
            let is_recorded = held.open().is_none() && held.outputs() == Some(&outputs) && held.standing.as_ref().is_some_and(|standing| standing.work == self.work);
            if !is_recorded {
                held.intend(self.action, self.work.clone(), receipt);
                held.complete(outputs);
            }
            held.protect(self.is_protected);
        });
        Ok(settling.await?)
    }
}

pub(super) struct AppRelease<'run> {
    pub app: &'run App,
    pub record: ReleaseRecord,
    pub launched: Mutex<Vec<(Name, Launch)>>,
    identity: Fingerprint,
    runnable: OnceCell<BTreeMap<Name, (Runnable, Digest)>>,
    configurations: BTreeMap<Name, OnceCell<Configuration>>,
}

impl<'run> AppRelease<'run> {
    pub(super) fn new(app: &'run App, contents: &Contents, hosts: impl IntoIterator<Item = Name>, (is_protected, state): (bool, &Snapshot)) -> Result<Self, DeploymentError> {
        let record = ReleaseRecord::new(&(&app.id).into(), Some(contents), is_protected, state)?;
        let configurations = hosts.into_iter().map(|host| (host, OnceCell::new())).collect();
        Ok(Self { app, record, launched: Mutex::default(), identity: contents.identity, runnable: OnceCell::new(), configurations })
    }

    fn runnable(&self, on: &Name) -> Result<&Runnable, DeploymentError> {
        self.runnable.get().and_then(|held| held.get(on)).map(|(runnable, _)| runnable).ok_or_else(|| zirbana_docker::DockerError::Missing { subject: self.app.id.to_string() }.into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    fn app(&self, name: &Name) -> Result<&AppRelease<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() }) }

    const fn apps_on<'host>(&'host self, runtime: &'host hosts::Runtime, observed: &'host Observation) -> AppHost<'host> {
        AppHost { docker: &runtime.docker, daemon: &runtime.daemon, project: &self.operator.project, observed, bound: self.bound }
    }

    // --- [ARTIFACTS]

    pub(super) async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let state = self.app(name)?;
        let address = &state.record.address;
        let is_replaced = self.claim.state().record(address).is_none_or(|record| record.open().is_none_or(|open| open.work == state.record.work));
        is_replaced.ok_or_else(|| refused(address, "has the routes of an unfinished release. Its ingress machine could not restore the earlier ones"))?;
        let engines = state.configurations.keys().map(|on| {
            let host = self.host(on)?;
            let runtime = host.ready()?;
            Ok(Engine { machine: &host.machine.id, docker: &runtime.docker, platform: &runtime.daemon.platform, builds: &runtime.builds })
        });
        let engines = NEVec::try_from_vec(engines.collect::<Result<Vec<_>, DeploymentError>>()?).ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() })?;
        let runnable = Box::pin(self.release.artifact(state.app, &engines, (self.images, self.bound))).await?;
        drop(state.runnable.set(runnable));
        Ok(())
    }

    // --- [PROCESSES]

    async fn configured(&self, state: &AppRelease<'run>, host: &Host<'_>) -> Result<Configuration, DeploymentError> {
        let id = &host.machine.id;
        let configuration = state.configurations.get(id.name()).ok_or_else(|| DeploymentError::Unplaced { environment: id.name().clone() })?;
        let configured = configuration.get_or_try_init(async || {
            let connectivity = self.paths(|paths| Ok(Connectivity::observe(self.operator.document, paths)))?;
            let (held, record) = (self.claim.state(), &self.claim.state().contents.record);
            let hosted = self.databases.iter().filter_map(|(&name, cell)| Some((name, cell.get()?))).collect();
            let target = (id, &host.ready()?.docker, &self.operator.project);
            let provided = connectivity.values(target, (self.operator.document, self.placement, state.app), (record, &hosted), &self.operator.held.names, self.bound).await?;
            drop(held);
            configuration::deployed(state.app, self.named, provided)
        });
        configured.await.cloned()
    }

    pub(super) async fn run_process(&self, reference: &ProcessReference, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let run = self.placement.processes.iter().find(|run| run.process == *reference).ok_or_else(|| DeploymentError::Unplaced { environment: reference.process.clone() })?;
        let state = self.app(reference.app.name())?;
        if run.trigger.is_task() {
            return Box::pin(self.run_task(state, &reference.process, run.on.keys().next().0, step)).await;
        }
        let started = join_all(run.on.iter().map(|(on, copies)| Box::pin(self.launch(state, reference, on, *copies)))).await;
        DeploymentError::all(started.into_iter().filter_map(Result::err)).map(|()| Outputs::default())
    }

    async fn launch(&self, state: &AppRelease<'run>, reference: &ProcessReference, on: &Id<{ Kind::Machine }>, copies: NonZero<usize>) -> Result<(), DeploymentError> {
        let host = self.host(on.name())?;
        let runtime = host.ready()?;
        let observed = host.settled.get().ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        let image = state.runnable(on.name())?;
        let configuration = self.configured(state, host).await?;
        let is_routed = self.placement.routes.iter().any(|route| matches!(&route.route.target, zirbana::route::Target::Declared(address) if *address == Address::from(reference)));
        let origin = self.paths(|paths| origin(paths, on))?;
        let running = Runtime { is_routed, origin, devices: &runtime.devices, release: self.release.identity.revision };
        let (name, process) = state.app.processes().find(|(held, _)| **held == reference.process).ok_or_else(|| DeploymentError::Unplaced { environment: reference.process.clone() })?;
        let mode = Mode::Release { runtime: &running, document: self.operator.document, environment: self.named };
        let replicas = (1..=copies.get()).map(NonZero::new).collect::<Vec<_>>();
        let workload = Workload { app: state.app, name, process, mode, image, configuration: &configuration };
        let (launched, failed) = self.apps_on(runtime, observed).launch(&workload, &replicas, &self.desired).await?;
        let images = state.runnable.get().into_iter().flatten().map(|(machine, (_, digest))| (machine.clone(), digest.clone())).collect::<BTreeMap<_, _>>();
        let placed = launched.iter().filter_map(|launch| Some((launch.name.clone(), replica(on.name(), launch)?))).collect::<Vec<_>>();
        let advancing = state.record.advance(self.claim, |held| {
            if placed.iter().any(|(unit, replica)| held.containers.get(unit) != Some(replica)) {
                held.containers.extend(placed);
                held.images = images;
            }
        });
        advancing.await?;
        state.launched.lock().unwrap_or_else(PoisonError::into_inner).extend(launched.into_iter().map(|launch| (on.name().clone(), launch)));
        DeploymentError::all(failed)
    }

    // --- [TASKS]

    async fn run_task(&self, state: &AppRelease<'run>, name: &Name, on: &Id<{ Kind::Machine }>, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let (host, app) = (self.host(on.name())?, state.app);
        let runtime = host.ready()?;
        let (name, process) = app.processes().find(|(held, _)| *held == name).ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() })?;
        let sent = step.receipt::<Attempt>()?.filter(|sent| sent.container.is_some());
        let is_here = sent.as_ref().is_none_or(|sent| sent.machine.as_ref() == Some(on));
        is_here.ok_or_else(|| refused(&step.change.address, "was started on a different machine"))?;
        let observed = host.settled.get().ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        let device = runtime.devices.get(&(ProcessReference { app: app.id.clone(), process: name.clone() }, NonZero::<usize>::MIN)).cloned();
        let record = self.claim.state().contents.record.clone();
        let task = Task { host: self.apps_on(runtime, observed), app, name, process, machine: Some(on.clone()), device, instances: &host.target.instances, record: &record };
        let prepare = async { Ok((state.runnable(on.name())?, self.configured(state, host).await?)) };
        Box::pin(task.run(core::future::ready(Ok(state.identity)), prepare, step)).await
    }

    // --- [TRAFFIC]

    pub(super) async fn open_gateway(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let runtime = host.ready()?;
        let gateway = Gateway::new(&runtime.docker, &self.operator.project, &host.machine.id);
        let observed = host.settled.get().ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() })?;
        let ingress = Ingress { gateway, observed, environment: self.named, placement: self.placement, proxy: OnceCell::new(), tunnels: Mutex::default(), bound: self.bound };
        let private = self.paths(|paths| ingress.private(paths))?;
        let has_moved = publications(&self.claim.state())?.iter().all(|(_, held)| held.gateway != host.machine.id);
        let mut account = None;
        for left in self.planning.leaving()?.iter().filter(|_| has_moved).filter_map(|earlier| self.host(earlier).ok()?.runtime.get()) {
            account = account.or(ingress::account(&left.docker, &self.operator.project).await?);
        }
        ingress.open(&private, runtime.connection.host(), account.as_deref()).await?;
        drop(self.ingress.set(ingress));
        Ok(())
    }

    pub(super) async fn leave_gateway(&self, name: &Name, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let remaining = dns::outdated(&self.claim.state())?.and_then(|expiry| Duration::try_from(expiry.duration_since(Timestamp::now())).ok());
        OptionFuture::from(remaining.map(|remaining| step.idle(sleep(remaining)))).await.transpose()?;
        ingress::close(&self.host(name)?.ready()?.docker, &self.operator.project, self.bound).await.map(|()| Outputs::default())
    }

    fn entrance(&self) -> Result<&Ingress<'run>, DeploymentError> {
        self.ingress.get().ok_or_else(|| DeploymentError::Unsupported { target: self.named.id.name().clone(), reason: "the ingress proxy is not running".to_owned() })
    }

    pub(super) async fn connect_tunnel(&self, address: &Address) -> Result<(), DeploymentError> {
        let tunnel = address.parent().unwrap_or_else(|| address.clone());
        let held = self.claim.state().held(&tunnel)?.ok_or_else(|| refused(&tunnel, "has no recorded native identity"))?;
        self.entrance()?.connect(&tunnel, &held, &self.operator.accounts, expected(Kind::Tunnel).unwrap_or_default()).await
    }

    pub(super) async fn publish_app(&self, name: &Name) -> Result<(), DeploymentError> {
        let (record, backends) = match (self.apps.get(name), self.removed.get(name)) {
            (Some(state), _) => {
                let launched = state.launched.lock().unwrap_or_else(PoisonError::into_inner);
                let backends = launched.iter().filter_map(|(host, launch)| Some((host.clone(), Backend { process: launch.reference.clone(), id: launch.id.clone()?, port: launch.port? })));
                (&state.record, backends.collect())
            }
            (None, Some(record)) => (record, Vec::new()),
            (None, None) => return Err(DeploymentError::Unplaced { environment: name.clone() }),
        };
        let recording = async |publication: &Publication| record.advance(self.claim, |running| running.routes = Some(publication.clone())).await;
        self.publish(&Segment::App(name.clone()).into(), &backends, (record.published().await, recording)).await.map(drop)
    }

    pub(super) async fn publish_container(&self, owner: &Address, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let standing = step.standing().and_then(|outputs| outputs.values.get(ROUTES)).map(serde_path_to_error::deserialize).transpose()?;
        let held = Published { standing, open: step.receipt()? };
        let publication = self.publish(owner, &[], (held, async |publication: &Publication| Ok(step.submit(publication).await?))).await?;
        Ok(Outputs::default().with(ROUTES, &publication)?)
    }

    async fn publish(&self, owner: &Address, backends: &[(Name, Backend)], held: (Published, impl AsyncFnOnce(&Publication) -> Result<(), DeploymentError>)) -> Result<Publication, DeploymentError> {
        let engine = |name: &Name| -> Result<(&'run Docker, Option<IpAddr>), DeploymentError> {
            let host = self.host(name)?;
            Ok((&host.ready()?.docker, self.paths(|paths| origin(paths, &host.machine.id))?))
        };
        let routes = routed(self.placement).remove(owner).unwrap_or_default();
        let file = ingress::file(owner, &publications(&self.claim.state())?);
        self.entrance()?.publish((&file, &routes), engine, backends, held).await
    }

    pub(super) async fn announce(&self, host: &Domain, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let ingress = self.entrance()?;
        let connected = self.host(ingress.gateway.owner.name())?.ready()?.connection.host();
        ingress.announce(host, connected, &self.operator.accounts, (step, &self.claim.state()), expected(Kind::Route).unwrap_or_default()).await
    }

    // --- [COMMITS]

    pub(super) async fn release_app(&self, name: &Name, needs: BTreeSet<Address>) -> Result<Outputs, DeploymentError> {
        let Some(state) = self.apps.get(name) else { return self.finish_app(name, &[]).await.map(|()| Outputs::default()) };
        let launched = core::mem::take(&mut *state.launched.lock().unwrap_or_else(PoisonError::into_inner));
        let released = if needs.is_empty() { self.commit_app(state, &launched).await } else { self.restore_app(state, needs).await };
        state.launched.lock().unwrap_or_else(PoisonError::into_inner).extend(launched);
        released
    }

    async fn commit_app(&self, state: &AppRelease<'run>, launched: &[(Name, Launch)]) -> Result<Outputs, DeploymentError> {
        self.claim.require_current().await?;
        self.finish_app(state.app.id.name(), launched).await?;
        let containers = launched.iter().filter_map(|(machine, launch)| Some((launch.name.clone(), replica(machine, launch)?))).collect();
        let images = state.runnable.get().into_iter().flatten().map(|(machine, (_, digest))| (machine.clone(), digest.clone())).collect();
        Running { images, containers, routes: state.record.running.lock().await.routes.clone().filter(|held| !held.is_empty()) }.outputs()
    }

    async fn finish_app(&self, name: &Name, launched: &[(Name, Launch)]) -> Result<(), DeploymentError> {
        let names = self.apps.get(name).map_or_else(|| BTreeSet::from([name.clone()]), |state| state.app.names().cloned().collect());
        let finished = join_all(self.hosts.iter().filter_map(|(&on, host)| {
            let (runtime, observed) = (host.runtime.get()?, host.settled.get()?);
            let here = launched.iter().filter(|(held, _)| held == on).map(|(_, launch)| launch).collect::<Vec<_>>();
            let names = &names;
            Some(async move { self.apps_on(runtime, observed).finish(names, &here).await.map_err(|error| error.at(Segment::Machine(on.clone()))) })
        }));
        DeploymentError::all(finished.await.into_iter().filter_map(Result::err))
    }

    async fn restore_app(&self, AppRelease { app, record, .. }: &AppRelease<'run>, needs: BTreeSet<Address>) -> Result<Outputs, DeploymentError> {
        let id = &app.id;
        if let Some(open) = record.published().await.open {
            Gateway::new(&self.host(open.gateway.name())?.ready()?.docker, &self.operator.project, &open.gateway).restore(&open).await?;
        }
        let is_serving = self.planning.running_apps().contains_key(id.name());
        let restored = join_all(self.hosts.iter().filter_map(|(&on, host)| {
            let (runtime, observed) = (host.runtime.get()?, host.settled.get()?);
            let names = self.wanted().filter(|(process, machine, _)| process.app == *id && machine.name() == on).map(|(.., name)| name).collect::<Vec<_>>();
            Some(async move { self.apps_on(runtime, observed).withdraw(&names, is_serving).await.map_err(|error| error.at(Segment::Machine(on.clone()))) })
        }));
        DeploymentError::all(restored.await.into_iter().filter_map(Result::err))?;
        let reason = format!("{} did not finish", needs.iter().format(", "));
        let processes = self.wanted().filter(|(process, ..)| process.app == *id).map(|(process, ..)| Address::from(process)).collect::<BTreeSet<_>>();
        let undone = self.claim.update(|draft| {
            let before = &self.planning.state.records;
            draft.records.retain(|address, _| !processes.contains(address));
            draft.records.extend(before.iter().filter(|(address, _)| processes.contains(address)).map(|(address, held)| (address.clone(), held.clone())));
            draft.records.entry(record.address.clone()).or_default().reject(reason);
            Ok::<_, StateFailure>(())
        });
        undone.await?;
        Err(DeploymentError::Unreleased { app: id.name().clone(), needs })
    }

    pub(super) fn wanted(&self) -> impl Iterator<Item = (&'run ProcessReference, &'run Id<{ Kind::Machine }>, String)> {
        let continuous = self.placement.processes.iter().filter(|run| !run.trigger.is_task());
        let copies = continuous.flat_map(|run| run.on.iter().flat_map(move |(on, copies)| (1..=copies.get()).map(move |replica| (&run.process, on, NonZero::new(replica)))));
        copies.map(|(process, on, replica)| (process, on, process_name(&self.operator.project, process.app.name(), &process.process, replica)))
    }
}

fn replica(machine: &Name, Launch { reference, replica, id, .. }: &Launch) -> Option<Replica> {
    Some(Replica { machine: machine.clone(), process: reference.clone(), number: *replica, id: id.clone()? })
}
