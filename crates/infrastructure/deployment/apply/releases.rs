use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator};
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::Docker;
use zirbana_state::StateFailure;

use super::Deploying;
use super::hosts::Host;
use crate::DeploymentError;
use crate::application::configuration::{self, Configuration};
use crate::application::container::process_name;
use crate::application::image::Runnable;
use crate::application::process::Launch;
use crate::application::{Runtime, deployed, finish, seeds, task, withdraw};
use crate::ingress::{Backend, Gateway, Ingress, origin, routed};
use crate::journal::{Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::network::connectivity::Connectivity;
use crate::storage::refused;
use crate::suppliers::expected;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct AppRelease<'run> {
    pub app: &'run App,
    pub runnable: OnceCell<BTreeMap<Name, Runnable>>,
    pub launched: Mutex<Vec<(Name, Launch)>>,
    configurations: BTreeMap<Name, OnceCell<Configuration>>,
}

impl<'run> AppRelease<'run> {
    pub(super) fn new(app: &'run App, hosts: impl IntoIterator<Item = Name>) -> Self {
        Self { app, runnable: OnceCell::new(), launched: Mutex::default(), configurations: hosts.into_iter().map(|host| (host, OnceCell::new())).collect() }
    }

    fn runnable(&self, on: &Name) -> Result<&Runnable, DeploymentError> {
        self.runnable.get().and_then(|held| held.get(on)).ok_or_else(|| zirbana_docker::DockerError::Missing { subject: self.app.id.to_string() }.into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    fn app(&self, name: &Name) -> Result<&AppRelease<'run>, DeploymentError> { self.apps.get(name).ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() }) }

    // --- [ARTIFACTS]

    pub(super) async fn acquire(&self, name: &Name) -> Result<(), DeploymentError> {
        let state = self.app(name)?;
        let hosts = state.configurations.keys().map(|host| Ok((self.host(host)?, self.host(host)?.ready()?))).collect::<Result<Vec<_>, DeploymentError>>()?;
        let platforms = hosts
            .into_iter()
            .map(|(host, runtime)| {
                let platform = &runtime.daemon.platform;
                ((platform.os().to_string(), platform.architecture().to_string(), platform.variant().clone()), (&host.machine.id, runtime))
            })
            .into_group_map();
        let acquired = join_all(platforms.into_values().filter_map(NEVec::try_from_vec).map(async |targets| {
            let targets = NEVec::from((targets.first().to_owned(), targets.iter().skip(1).copied().collect::<Vec<_>>()));
            let engines = targets.iter().map(|(machine, runtime)| (*machine, &runtime.docker, &runtime.daemon)).collect::<Vec<_>>();
            let Some(engines) = NEVec::try_from_vec(engines) else { return Ok(Vec::new()) };
            Box::pin(self.release.artifact(self.host, state.app, &engines, &targets.first().1.builds, (self.images, self.bound), self.claim)).await
        }));
        let runnable = acquired.await.into_iter().flatten_ok().collect::<Result<BTreeMap<_, _>, _>>()?;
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

    pub(super) async fn run_process(&self, reference: &ProcessReference) -> Result<(), DeploymentError> {
        let run = self.placement.processes.iter().find(|run| run.process == *reference).ok_or_else(|| DeploymentError::Unplaced { environment: reference.process.clone() })?;
        let state = self.app(reference.app.name())?;
        if run.trigger.is_task() {
            return Box::pin(self.run_task(state, &reference.process, run.on.keys().next().0)).await;
        }
        let started = join_all(run.on.iter().map(|(on, copies)| Box::pin(self.launch(state, reference, on, *copies)))).await;
        DeploymentError::all(started.into_iter().filter_map(Result::err))
    }

    async fn launch(&self, state: &AppRelease<'run>, reference: &ProcessReference, on: &Id<{ Kind::Machine }>, copies: NonZero<usize>) -> Result<(), DeploymentError> {
        let host = self.host(on.name())?;
        let runtime = host.ready()?;
        let observed = host.settled.get().ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        let image = state.runnable(on.name())?;
        let configuration = self.configured(state, host).await?;
        let operations = (1..=copies.get()).filter_map(NonZero::new).map(|replica| self.process_operation(on, reference, Some(replica))).collect::<Vec<_>>();
        self.claim
            .update(|draft| {
                let now = Timestamp::now();
                operations.iter().try_for_each(|id| draft.journal_mut().intend(id, now, Some(on.clone())).map(drop))
            })
            .await
            .map_err(|error: StateFailure| error)?;
        let is_routed = self.placement.routes.iter().any(|route| matches!(&route.route.target, zirbana::route::Target::Declared(address) if *address == Address::from(reference)));
        let origin = self.paths(|paths| origin(paths, on))?;
        let running = Runtime { is_routed, origin, devices: &runtime.devices, release: self.release.identity.revision };
        let target = (&runtime.docker, &runtime.daemon, &self.operator.project);
        let row = (state.app, &reference.process, copies);
        let (launched, failed) = deployed(target, (self.operator.document, self.named, self.host), row, (image, &configuration), (observed, &self.desired), &running).await?;
        self.claim
            .update(|draft| {
                launched.iter().try_for_each(|launch| {
                    let operation = self.process_operation(on, reference, launch.replica);
                    let held = draft.journal().get(&operation).and_then(|held| held.receipts().last());
                    let known = held.and_then(|receipt| if let NativeReceipt::Process { id, .. } = receipt { Some(id) } else { None });
                    let started = launch.id.as_ref().filter(|id| Some(*id) != known);
                    let receipt = started.map(|id| NativeReceipt::Process { id: id.clone(), predecessor: launch.predecessor.clone() });
                    receipt.map_or(Ok(()), |receipt| draft.journal_mut().receive(&operation, receipt))
                })
            })
            .await
            .map_err(|error: StateFailure| error)?;
        state.launched.lock().unwrap_or_else(PoisonError::into_inner).extend(launched.into_iter().map(|launch| (on.name().clone(), launch)));
        DeploymentError::all(failed)
    }

    fn process_operation(&self, on: &Id<{ Kind::Machine }>, reference: &ProcessReference, replica: Option<NonZero<usize>>) -> OperationId {
        self.release.operation(OperationTarget::Process { machine: on.clone(), app: reference.app.clone(), process: reference.process.clone(), replica }, OperationAction::Apply)
    }

    // --- [TASKS]

    async fn run_task(&self, state: &AppRelease<'run>, name: &Name, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (host, app, project) = (self.host(on.name())?, state.app, &self.operator.project);
        let runtime = host.ready()?;
        let (name, process) = app.processes().find(|(held, _)| *held == name).ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() })?;
        let operation = match &process.run {
            Trigger::Continuous => return Ok(()),
            Trigger::Release => {
                let (recorded, target) = (self.claim.state(), OperationTarget::Task { app: app.id.clone(), process: name.clone(), replica: None });
                let operation = self.release.task(&recorded, target.clone());
                if let Some(earlier) = recorded.journal().unsettled_for(&target, OperationAction::Run).filter(|(id, _)| **id != operation) {
                    task::finish_earlier(&runtime.docker, &ProcessReference { app: app.id.clone(), process: name.clone() }, earlier, self.claim).await?;
                }
                operation
            }
            Trigger::Seed(key) => {
                let unbound = || DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("{name} has no bound database request {key} on {on}") };
                let (instance, native_name) = seeds::binding(app, &zirbana_placement::connection::Bindings::new(&host.target.instances), key)?.ok_or_else(unbound)?;
                let database = seeds::database_identity(&runtime.docker, project, instance, native_name).await?;
                seeds::check_cluster(&self.claim.state().contents.record, instance, native_name, database)?;
                match seeds::recorded(&self.claim.state(), &OperationTarget::Seed { app: app.id.clone(), process: name.clone(), database }) {
                    Some((recorded, _)) => recorded.clone(),
                    None => return Ok(()),
                }
            }
        };
        let prepare = async { Ok((state.runnable(on.name())?, self.configured(state, host).await?)) };
        let device = runtime.devices.get(&(ProcessReference { app: app.id.clone(), process: name.clone() }, NonZero::<usize>::MIN));
        Box::pin(task::run((&runtime.docker, &runtime.daemon, project), app, (name, process), prepare, (device, Some(on)), &operation, self.claim)).await
    }

    // --- [TRAFFIC]

    pub(super) async fn open_gateway(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let runtime = host.ready()?;
        let gateway = Gateway::new(&runtime.docker, &self.operator.project, &host.machine.id);
        let observed = host.settled.get().ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() })?;
        let ingress = Ingress { gateway, observed, environment: self.named, placement: self.placement, proxy: OnceCell::new(), tunnels: Mutex::default(), bound: self.bound };
        let private = self.paths(|paths| ingress.private(paths))?;
        ingress.open(&private, runtime.connection.host()).await?;
        drop(self.ingress.set(ingress));
        Ok(())
    }

    fn entrance(&self) -> Result<&Ingress<'run>, DeploymentError> {
        self.ingress.get().ok_or_else(|| DeploymentError::Unsupported { target: self.named.id.name().clone(), reason: "the ingress proxy is not running".to_owned() })
    }

    pub(super) async fn connect_tunnel(&self, address: &Address) -> Result<(), DeploymentError> {
        let tunnel = address.parent().unwrap_or_else(|| address.clone());
        let held = self.claim.state().held(&tunnel)?.ok_or_else(|| refused(&tunnel, "has no recorded native identity"))?;
        self.entrance()?.connect(&tunnel, &held, &self.operator.accounts, expected(Kind::Tunnel).unwrap_or_default()).await
    }

    pub(super) async fn publish(&self, owner: &Address) -> Result<(), DeploymentError> {
        let (ingress, revision) = (self.entrance()?, self.release.identity.revision);
        let unrestored =
            self.host(ingress.gateway.owner.name())?.unrestored.lock().unwrap_or_else(PoisonError::into_inner).extract_if(.., |(held, _)| held.parent().as_ref() == Some(owner)).collect::<Vec<_>>();
        DeploymentError::all(unrestored.into_iter().map(|(_, error)| error))?;
        let Some(routes) = routed(self.placement).remove(owner) else { return ingress.withdraw(owner, (self.claim, revision)).await };
        let backends = match owner.segments() {
            [Segment::App(name)] => {
                let launched = self.app(name)?.launched.lock().unwrap_or_else(PoisonError::into_inner);
                launched.iter().filter_map(|(host, launch)| Some((host.clone(), Backend { process: launch.reference.clone(), id: launch.id.clone()?, port: launch.port? }))).collect()
            }
            _ => Vec::new(),
        };
        let engine = |name: &Name| -> Result<(&'run Docker, Option<IpAddr>), DeploymentError> {
            let host = self.host(name)?;
            Ok((&host.ready()?.docker, self.paths(|paths| origin(paths, &host.machine.id))?))
        };
        ingress.publish((owner, &routes), engine, &backends, (self.claim, revision)).await
    }

    pub(super) async fn announce(&self, host: &Domain, within: Duration) -> Result<(), DeploymentError> {
        let ingress = self.entrance()?;
        let connected = self.host(ingress.gateway.owner.name())?.ready()?.connection.host();
        ingress.announce(host, connected, self.claim, self.release.identity.revision, &self.operator.accounts, within).await
    }

    // --- [COMMITS]

    pub(super) async fn release_app(&self, name: &Name, needs: BTreeSet<Address>) -> Result<(), DeploymentError> {
        let Some(state) = self.apps.get(name) else { return self.finish_app(name, &[]).await };
        let launched = core::mem::take(&mut *state.launched.lock().unwrap_or_else(PoisonError::into_inner));
        let released = if needs.is_empty() { self.commit_app(&state.app.id, &launched).await } else { self.restore_app(&state.app.id, needs).await };
        state.launched.lock().unwrap_or_else(PoisonError::into_inner).extend(launched);
        released
    }

    async fn commit_app(&self, id: &Id<{ Kind::App }>, launched: &[(Name, Launch)]) -> Result<(), DeploymentError> {
        self.claim.require_current().await?;
        let revision = self.release.identity.revision;
        if let Some(ingress) = self.ingress.get() {
            ingress.gateway.commit(&id.into(), (self.claim, revision)).await?;
        }
        self.finish_app(id.name(), launched).await?;
        let containers = launched.iter().filter_map(|(_, launch)| launch.id.clone()).sorted().collect();
        let committing = self.claim.update(|draft| {
            let (journal, now) = (draft.journal_mut(), Timestamp::now());
            self.settle_processes(journal, id, &OperationOutcome::Applied, now)?;
            let released = self.release.operation(OperationTarget::App(id.clone()), OperationAction::Apply);
            journal.intend(&released, now, None)?;
            if journal.require(&released)?.outcome().is_none() { journal.complete(&released, NativeReceipt::Workloads { containers }, now) } else { Ok(()) }
        });
        Ok(committing.await.map_err(|error: StateFailure| error)?)
    }

    fn settle_processes(&self, journal: &mut Journal, id: &Id<{ Kind::App }>, outcome: &OperationOutcome, now: Timestamp) -> Result<(), StateFailure> {
        let unsettled = journal.unsettled().filter(|(held, _)| held.revision == self.release.identity.revision && matches!(&held.target, OperationTarget::Process { app, .. } if app == id));
        let unsettled = unsettled.map(|(held, _)| held.clone()).collect::<Vec<_>>();
        unsettled.iter().try_for_each(|held| journal.finish(held, outcome.clone(), now))
    }

    async fn finish_app(&self, name: &Name, launched: &[(Name, Launch)]) -> Result<(), DeploymentError> {
        let finished = join_all(self.hosts.iter().filter_map(|(&on, host)| {
            let (runtime, observed) = (host.runtime.get()?, host.settled.get()?);
            let here = launched.iter().filter(|(held, _)| held == on).map(|(_, launch)| launch).collect::<Vec<_>>();
            Some(async move { finish((&runtime.docker, &self.operator.project), name, &here, observed, self.bound).await.map_err(|error| error.at(Segment::Machine(on.clone()))) })
        }));
        DeploymentError::all(finished.await.into_iter().filter_map(Result::err))
    }

    async fn restore_app(&self, id: &Id<{ Kind::App }>, needs: BTreeSet<Address>) -> Result<(), DeploymentError> {
        let reason = format!("{} did not finish", needs.iter().format(", "));
        if let Some(ingress) = self.ingress.get() {
            ingress.gateway.restore(&ingress.gateway.publication(&id.into(), self.release.identity.revision), self.claim, reason.clone()).await?;
        }
        let is_serving = self.running_apps().contains_key(id.name());
        let restored = join_all(self.hosts.iter().filter_map(|(&on, host)| {
            let (runtime, observed) = (host.runtime.get()?, host.settled.get()?);
            let names = self.wanted().filter(|(process, machine, _)| process.app == *id && machine.name() == on).map(|(.., name)| name).collect::<Vec<_>>();
            Some(async move { withdraw((&runtime.docker, &self.operator.project), &names, (observed, is_serving)).await.map_err(|error| error.at(Segment::Machine(on.clone()))) })
        }));
        DeploymentError::all(restored.await.into_iter().filter_map(Result::err))?;
        self.claim.update(|draft| self.settle_processes(draft.journal_mut(), id, &OperationOutcome::Rejected { reason }, Timestamp::now())).await.map_err(|error: StateFailure| error)?;
        Err(DeploymentError::Unreleased { app: id.name().clone(), needs })
    }

    pub(super) fn wanted(&self) -> impl Iterator<Item = (&'run ProcessReference, &'run Id<{ Kind::Machine }>, String)> {
        let continuous = self.placement.processes.iter().filter(|run| !run.trigger.is_task());
        let copies = continuous.flat_map(|run| run.on.iter().flat_map(move |(on, copies)| (1..=copies.get()).map(move |replica| (&run.process, on, NonZero::new(replica)))));
        copies.map(|(process, on, replica)| (process, on, process_name(&self.operator.project, process.app.name(), &process.process, replica)))
    }
}
